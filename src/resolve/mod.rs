//! Resolution (overview §8): the problem of each domain, the candidates of its packages, and its policy.
//!
//! [`Request`] derives the problem of one domain from the loaded project. [`ResolveRequest::filter`] applies the policy
//! to the versions of one package before the solver reads them. [`resolve`] solves the problem, and the validator checks
//! each answer.

pub(crate) mod cargo;
mod encode;
mod explain;
pub mod inventory;
mod lock;
mod policy;
mod request;
mod solve;
mod validate;
mod versions;
mod why;

use std::{
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub use encode::Index;
pub use explain::{Explanation, explain};
pub use lock::{
    Added, Addition, Audited, Bound, Drafted, Locked, Minimum, Move, Nightly, Owner, Precise, Replayed, Report,
    Resolved, Solved, Update, Updated, file, holds, instant, lowest, unsolved,
};
pub(crate) use lock::{
    CargoLock, Stable, ToolBindings, ToolDeclaration, ToolSolution, allowance, cargo_records, cargo_source, dist,
    duplicates, gone, identity, identity_of, keeps_cargo_lock, needs_each_lock, pinned,
    published as published_toolchain, span, translate, unbound, unmatched,
};
pub(crate) use lock::{PlanLocks, UpdateEdits, Withdrawal, YankRequest, YankStatus, reconsider};
pub use policy::{Exclusion, Filter, Filtered};
pub(crate) use policy::{consolidate, duplicated};
pub use request::Request;
pub use solve::Stats;
pub use validate::{Record, Solution};
pub use versions::Versions;
pub(crate) use versions::{Asked, Written};
pub use why::{Explained, Why};

fn narrow(index: usize) -> u32 {
    u32::try_from(index).expect("fewer than 2^32 items")
}

use crate::{
    diagnostic::Diagnostic,
    digest::{Sha256, Sink},
    format::{
        index,
        semver::{Bucket, Version, VersionReq},
        state::{Decoder, Persist, Writer, persist},
    },
    model::{
        Joining, Names, Sym,
        hash::{FastMap, FastSet},
    },
    project::{self, Allowance, DUPLICATES, Dep, Feature, Patch, Source, Unread},
    vcs::Revision,
};

/// The problem of one domain: its members, their requirements, its policy, and its target set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveRequest {
    /// Each member of the domain, in the order of the packages of the project.
    pub roots: Vec<Member>,
    /// Each requirement of a member on a package outside the workspace, in the order of the members and their entries.
    pub requirements: Vec<Requirement>,
    /// Each requirement of the target role whose condition holds on no declared target. The `target` filter removed it.
    pub removed: Vec<Requirement>,
    /// The root `[patch]` entries.
    pub patches: Vec<Patch>,
    /// The policy of the domain.
    pub policy: Policy,
    /// `[toolchain] targets`: the target set of the target role. Empty when the set is open.
    pub targets: Vec<String>,
    /// `[registries]`: each alternative registry, by name, and the URL of its sparse index.
    pub registries: Vec<(String, String)>,
    /// Each registry of `registries` by the URL of its index: the source of an edge that names the URL.
    pub indexes: Vec<(String, Source)>,
}

impl ResolveRequest {
    /// An edge that names a registry by the URL of its index takes the root `[registries]` entry at that URL.
    pub(super) fn indexed<'s>(&'s self, source: &'s Source) -> &'s Source {
        let Source::Registry(url) = source else {
            return source;
        };
        (self.indexes.iter())
            .find(|(index, _)| **index == **url)
            .map_or(source, |(_, registry)| registry)
    }
}

/// The source of each registry of `registries` by the URL of its index.
#[must_use]
pub fn indexes(registries: &[(String, String)]) -> Vec<(String, Source)> {
    (registries.iter())
        .map(|(name, url)| (url.clone(), Source::Registry(name.as_str().into())))
        .collect()
}

/// A member of a domain: a root of its problem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// Its package name.
    pub name: Sym,
    /// Its directory, relative to the root.
    pub dir: PathBuf,
    /// `links`: the native library that its build script links.
    pub links: Option<Sym>,
    /// `rust-version`: the oldest rustc that builds it for its users, which its `msrv` solution proves.
    pub rust_version: Option<Version>,
    /// Its version, which an index edge that a root `[patch]` gives to the member must match.
    pub version: Option<Version>,
}

/// A requirement of a member on a package outside the workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requirement {
    /// The key that wrote its version.
    pub id: Key,
    /// The key path of its entry in the manifest of its member, as `test-deps.tokio`: the path of `id`, unless a shared
    /// table wrote the version.
    pub entry: String,
    /// The member, as an index into [`ResolveRequest::roots`].
    pub member: u32,
    /// The entry, whose target is the package outside the workspace.
    pub dep: Dep,
    /// The declared targets where it applies, as indices into [`ResolveRequest::targets`]. `None` where it applies on
    /// each target: in the host role, and in an open set.
    pub targets: Option<Vec<u32>>,
}

/// The origin of a constraint: a manifest, relative to the root with `/`, and a dotted key path. It holds
/// no span, so an edit elsewhere in the manifest never changes it. Keys order by their text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    /// The manifest, such as `crates/app/subrosa.toml`.
    pub manifest: String,
    /// The key path, such as `deps.serde`.
    pub path: String,
}

/// The policy of a domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    /// `[policy] duplicates`: `deny-public`, `deny`, or `warn`.
    pub duplicates: &'static str,
    /// `[policy] min-publish-age`, in seconds. 0 turns it off.
    pub min_publish_age: u64,
    /// The version bans, their permitted dependents, and the last expiry that can exempt each rule.
    pub(crate) denied: Vec<Denied>,
    /// Restrictions on features that a dependency requests, with the last expiry that can exempt each rule.
    pub(crate) features: Vec<(crate::project::supply::Features, i64)>,
    /// The targets that the bans and the restrictions judge. Empty for each target.
    pub(crate) judged: Vec<crate::toolchain::Facts>,
    /// `[policy.allow]`: each entry, in source order.
    pub allow: Vec<Allowance>,
    /// The MSRV bound of an `msrv` solution, with the first member that declares it. Each member holds its own
    /// `rust-version`, so the query leaves it empty, and a resolve sets it on the copy of each `msrv` solution.
    pub msrv: Option<(Version, u32)>,
    /// The release of the `build` toolchain, with no prerelease, which bounds each candidate of the `default` solution.
    /// The lock holds the toolchain, so only a resolve sets it, on its own copy of the request, and no state keeps it.
    pub toolchain: Option<Version>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Denied {
    name: Sym,
    via: Vec<Sym>,
    version: Option<VersionReq>,
    reason: String,
    after: i64,
}
crate::format::state::persist!(Denied {
    name,
    via,
    version,
    reason,
    after
});

/// One version of one package: the index record type that the registry also serves (overview §9.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The package name.
    pub name: Sym,
    /// The version.
    pub version: Version,
    /// Where it comes from.
    pub source: Source,
    /// Each edge, as a dependency package lowers it. The source of an edge is the registry that it names.
    pub deps: Vec<Dep>,
    /// Each feature and its entries, from `features` and `features2` together.
    pub features: Vec<Feature>,
    /// `links`.
    pub links: Option<Sym>,
    /// `rust-version`.
    pub rust_version: Option<Version>,
    /// Whether its registry yanked it.
    pub yanked: bool,
    /// The SHA-256 of its archive. `None` for a path or git package.
    pub checksum: Option<Sha256>,
    /// When it was published, in seconds since the Unix epoch (UTC). `None` when unknown, which is never old.
    pub published: Option<i64>,
    /// What it holds that the encoding cannot state, such as an artifact dependency.
    pub unsupported: Option<String>,
    /// What the checksum log of its registry says of it. No index record holds it: the metadata service gives it from
    /// the lookup of each read.
    pub log: Logged,
    /// Where a git package is. No index file holds it: the metadata service gives it from the tree.
    pub pinned: Option<Arc<Pinned>>,
}

/// Where a git package is: the revision of its source, and its directory in the tree of the revision,
/// `""` for the top. The lock records both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    /// The commit.
    pub revision: Revision,
    /// The directory of the package in the tree.
    pub dir: String,
}

/// What the checksum log of its registry says of a candidate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Logged {
    /// No log checks its registry.
    #[default]
    Unchecked,
    /// The log of its registry does not hold it.
    Absent,
    /// The entry of the log.
    Entry(Arc<LogEntry>),
    /// A version of the archive of the operation: no log holds it, and the filters of
    /// the log, the publisher, and the publish age keep it.
    Staged,
}

/// The entry of a candidate in the checksum log of its registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// The index of its leaf in the log.
    pub leaf: u64,
    /// The line of the entry, whose leaf hashes it with a newline.
    pub line: String,
    /// The text of its publisher, as the lock writes it.
    pub publisher: String,
    /// Why the `publisher` filter holds it back: the publish before it that is stronger. `None` when none is.
    pub weaker: Option<String>,
}

impl Candidate {
    /// The candidate of one line of an index file of the registry `registry`, with its features in native semantics.
    /// A field that subrosa cannot state makes the candidate unsupported, so the `unsupported` filter removes it.
    ///
    /// # Errors
    ///
    /// The names cannot take a name of the line.
    pub fn read(names: &Joining<'_>, registry: &str, line: &[u8]) -> io::Result<Option<Self>> {
        let Some(record) = index::read(line) else {
            return Ok(None);
        };
        // Version 3 adds artifact dependencies, which subrosa reads as Cargo reads them with `-Z bindeps`.
        let mut unsupported = (record.v > 3).then(|| format!("the schema version {}", record.v));
        let (deps, features) = match project::published(|text| names.intern(text.as_bytes()), registry, &record) {
            Ok(lowered) => lowered,
            Err(Unread::Unsupported(reason)) => {
                unsupported.get_or_insert(reason);
                (Vec::new(), Vec::new())
            }
            Err(Unread::Names(error)) => return Err(error),
        };
        let checksum = match record.cksum.len() {
            64 => crate::digest::unhex(&record.cksum).map(Sha256::from_bytes),
            _ => None,
        };
        if checksum.is_none() {
            unsupported.get_or_insert_with(|| format!("the `cksum` `{}`", record.cksum));
        }
        Ok(Some(Self {
            name: names.intern(record.name.as_bytes())?,
            version: record.vers,
            source: Source::Registry(registry.into()),
            deps,
            features,
            links: (record.links.as_deref())
                .map(|links| names.intern(links.as_bytes()))
                .transpose()?,
            rust_version: record.rust_version,
            yanked: record.yanked,
            checksum,
            published: record.pubtime,
            unsupported,
            log: Logged::Unchecked,
            pinned: None,
        }))
    }
}

/// Versions retained where the resolve request permits. Holds each locked version by package source and
/// name. The filters exempt a preferred version from `yanked` and `publish-age`. A pinned version is the one version
/// of its bucket (`sr update --precise`).
#[derive(Clone, Debug, Default)]
pub struct Prefer {
    repair: Option<(
        Sym,
        Arc<crate::source::advisory::Advisory>,
        std::collections::BTreeSet<Version>,
    )>,
    versions: FastMap<(Source, Sym), Vec<Version>>,
    pins: FastMap<(Source, Sym), Version>,
    /// An explicit registry version applies even when the previous lock used another source.
    registry_pin: Option<(Sym, Version)>,
    /// The packages that take the lowest version that the rest of the solution permits ([`Prefer::lowest`]).
    lowest: FastSet<(Source, Sym)>,
    /// The newest trusted publish of each package that a read lock holds: its version and its publisher. Each higher
    /// version compares with it.
    publishers: FastMap<(Source, Sym), (Version, String)>,
    /// The packages that `sr update` names, which the solver decides first, in their order.
    first: Vec<Sym>,
    /// Whether the solver also decides first the bucket of each package of `first` whose requirement matches more than
    /// one bucket. Else that choice goes last, so it can take a bucket that the solution holds.
    choices: bool,
    /// The revision of each git source that a read lock holds.
    revisions: FastMap<Source, Revision>,
    /// Each edge that a read lock binds, with each bucket that it binds for the edge.
    edges: FastMap<Edge, Vec<Bucket>>,
    /// Active unit cycles that this plan already found in this domain.
    cycles: Arc<[Cycle]>,
}

/// An edge of a lock: its dependent, the package that it names, and its requirement. The dependent is a record with no
/// requirement, because a lock holds one edge of a record to a package, or `None` for the members.
type Edge = (Option<validate::Package>, Source, Sym, Option<VersionReq>);

/// The selected versions and edge bindings that enable one active cycle. Only the walk that
/// observed it can supply it. That walk keeps the same roots, target facts and feature request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cycle {
    pub(crate) versions: Vec<(validate::Package, Version)>,
    pub(crate) bindings: Vec<(Edge, Bucket)>,
    /// Indices into `versions` for the actual unit edges. They guide preference only.
    pub(crate) path: Vec<(usize, usize)>,
}

impl Prefer {
    /// The advisory and the installed versions it affects, for its public registry package alone.
    fn repair(
        &self,
        source: &Source,
        name: Sym,
    ) -> Option<(&crate::source::advisory::Advisory, &std::collections::BTreeSet<Version>)> {
        let (target, issue, versions) = self.repair.as_ref()?;
        (*target == name && source.is_crates_io()).then_some((issue, versions))
    }

    /// Prefers `version` of `name` from `source`.
    pub fn insert(&mut self, source: Source, name: Sym, version: Version) {
        let versions = self.versions.entry((source, name)).or_default();
        if !versions.contains(&version) {
            versions.push(version);
        }
    }

    /// Pins `version` of `name` from `source`: it is preferred, and each other version of its bucket leaves.
    pub fn pin(&mut self, source: Source, name: Sym, version: Version) {
        self.insert(source.clone(), name, version.clone());
        self.pins.insert((source, name), version);
    }

    /// Takes the lowest version of `name` from `source` that the rest of the solution permits. The solver decides it
    /// last, so no other package leaves its preferred version for it. A version that a read lock holds counts no more.
    pub(crate) fn lowest(&mut self, source: Source, name: Sym) {
        let package = (source, name);
        self.versions.remove(&package);
        self.pins.remove(&package);
        self.lowest.insert(package);
    }

    /// Whether `name` from `source` takes its lowest version: one of [`Prefer::lowest`], or the package of a repair.
    fn takes_lowest(&self, source: &Source, name: Sym) -> bool {
        self.lowest.contains(&(source.clone(), name)) || self.repair(source, name).is_some()
    }

    /// Notes that a read lock holds `version` of `name` from `source`, published by the trusted publisher `publisher`.
    /// The newest such version of a package counts.
    pub fn published(&mut self, source: Source, name: Sym, version: Version, publisher: String) {
        let newest = self
            .publishers
            .get(&(source.clone(), name))
            .is_none_or(|(held, _)| *held < version);
        if newest {
            self.publishers.insert((source, name), (version, publisher));
        }
    }

    /// Keeps the bucket that a read lock binds for an edge of the record `from`, or with `None` of a member. An edge
    /// whose requirement matches more than one bucket then keeps that bucket until `sr update` names its package.
    pub(crate) fn bind(
        &mut self,
        from: Option<validate::Package>,
        (source, name, bucket): validate::Package,
        requirement: Option<VersionReq>,
    ) {
        let requirement = requirement.filter(|_| from.is_none());
        let buckets = self.edges.entry((from, source, name, requirement)).or_default();
        if !buckets.contains(&bucket) {
            buckets.push(bucket);
        }
    }

    /// Each bucket that a read lock binds for an edge ([`Prefer::bind`]).
    pub(crate) fn bound(
        &self,
        from: Option<validate::Package>,
        (source, name): (&Source, Sym),
        requirement: Option<&VersionReq>,
    ) -> &[Bucket] {
        let requirement = requirement.filter(|_| from.is_none()).cloned();
        let edge = (from, source.clone(), name, requirement);
        self.edges.get(&edge).map_or(&[], Vec::as_slice)
    }

    /// Prefers each version of `solution`, a solution of `request`, and the bucket of each of its edges. They take the
    /// place of what a read lock holds for them.
    fn keep(&mut self, request: &ResolveRequest, solution: &Solution) {
        let package = |at: u32| {
            let candidate = solution.records()[at as usize].candidate();
            (
                candidate.source.clone(),
                candidate.name,
                candidate.version.compat_bucket(),
            )
        };
        let mut kept = Self::default();
        for (at, record) in (0..).zip(solution.records()) {
            let (source, name, _) = package(at);
            kept.insert(source, name, record.candidate().version.clone());
            for &(_, to) in record.edges() {
                kept.bind(Some(package(at)), package(to), None);
            }
        }
        for (requirement, to) in request.requirements.iter().zip(solution.requirements()) {
            if let (project::Target::External(written), &Some(to)) = (&requirement.dep.target, to) {
                kept.bind(None, package(to), written.version.clone());
            }
        }
        for (package, versions) in kept.versions {
            let held = self.versions.entry(package).or_default();
            held.retain(|held| {
                versions
                    .iter()
                    .all(|version| version.compat_bucket() != held.compat_bucket())
            });
            held.extend(versions);
        }
        self.edges.extend(kept.edges);
    }

    /// Keeps `revision` for the git source `source`, which a read lock holds, so its reference resolves no more.
    pub fn revision(&mut self, source: Source, revision: Revision) {
        self.revisions.insert(source, revision);
    }

    /// Drops the revision of the git source `source`, whose reference resolves again (`sr update`).
    pub(crate) fn forget_revision(&mut self, source: &Source) {
        self.revisions.remove(source);
    }

    pub(crate) fn revision_of(&self, source: &Source) -> Option<Revision> {
        self.revisions.get(source).copied()
    }

    pub(crate) fn publisher(&self, source: &Source, name: Sym) -> Option<&(Version, String)> {
        self.publishers.get(&(source.clone(), name))
    }

    /// Decides `name` first at its newest remaining version (`sr update <name>`), after each earlier name. Other
    /// packages' preferred versions move only where that decision forbids them.
    pub fn first(&mut self, name: Sym) {
        self.first.push(name);
    }

    pub(crate) fn choose_first(&mut self, choose: bool) {
        self.choices = choose;
    }

    pub(crate) fn place(&self, name: Sym) -> Option<u32> {
        (self.first.iter().position(|&first| first == name)).and_then(|place| u32::try_from(place).ok())
    }

    pub(crate) fn chooses_first(&self) -> bool {
        self.choices
    }

    /// The package of each preferred version.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &(Source, Sym)> {
        self.versions.keys()
    }

    pub(crate) fn versions(&self, source: &Source, name: Sym) -> &[Version] {
        self.versions.get(&(source.clone(), name)).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn pinned(&self, source: &Source, name: Sym) -> Option<&Version> {
        self.pins.get(&(source.clone(), name)).or_else(|| {
            let (package, version) = self.registry_pin.as_ref()?;
            (*package == name && matches!(source, Source::Registry(_))).then_some(version)
        })
    }

    /// As SemVer matches, and a pinned prerelease where `requirement` takes its release.
    pub(crate) fn takes(
        &self,
        (source, name): (&Source, Sym),
        requirement: Option<&VersionReq>,
        version: &Version,
    ) -> bool {
        takes(requirement, version, || self.pinned(source, name) == Some(version))
    }
}

/// A pin permits a prerelease when the requirement accepts its release.
fn takes(requirement: Option<&VersionReq>, version: &Version, pinned: impl FnOnce() -> bool) -> bool {
    requirement.is_none_or(|wanted| {
        wanted.matches(version)
            || (!version.pre.is_empty()
                && pinned()
                && wanted.matches(&Version::new(version.major, version.minor, version.patch)))
    })
}

/// What a solve of a request gives: a solution that the validator accepted, or the proof that none
/// exists, with its records.
#[derive(Debug)]
pub struct Resolution {
    /// The solution, or the conflict.
    pub outcome: Result<Solution, Conflict>,
    /// What the solve did.
    pub stats: Stats,
    /// The warnings of the filters and the policy (SR6002 to SR6004).
    pub diagnostics: Vec<Diagnostic>,
}

/// Validator-checked proof that a request has no solution. Holds an unconditional incompatibility, its derivation
/// tree's incompatibilities and facts, and the identities of their term variables.
#[derive(Debug)]
pub struct Conflict {
    root: u32,
    subjects: Vec<validate::Subject>,
    incompatibilities: Vec<solve::Incompatibility>,
    facts: Vec<encode::Fact>,
}

/// Why a resolve ends with no answer and no conflict.
#[derive(Debug)]
pub enum Stop {
    /// Metadata that is not available, or a filter that fails (SR6001). It is never an incompatibility.
    Failed(Diagnostic),
    /// An interrupt stopped the operation.
    Interrupted,
}

impl From<Diagnostic> for Stop {
    fn from(diagnostic: Diagnostic) -> Self {
        Self::Failed(diagnostic)
    }
}

/// Solves `request` against `index` at `now`, in Unix epoch seconds. Retains versions from
/// `prefer` where possible. The validator checks the answer, so a solution or a conflict that it gives holds.
///
/// The bans and the restrictions of the supply-chain policy judge the packages that a build can have, and a lock holds
/// more: Cargo locks a dependency below `cfg(any())` too. So the first solve applies them to the part of the graph that
/// a judged target has. The second solve adds the other packages and keeps the versions of the first. Where one of these
/// packages moves a kept version, the audit judges the version that the lock then holds.
///
/// # Errors
///
/// A [`Stop`]. An answer that the validator rejects is SR9001. A conflict is no error: it is the outcome of the
/// resolution.
pub fn resolve(
    request: &ResolveRequest,
    names: &Names,
    mut index: impl Index,
    now: i64,
    prefer: &Prefer,
) -> Result<Resolution, Stop> {
    if request.policy.denied.is_empty() && request.policy.features.is_empty() {
        return checked(request, names, index, now, prefer);
    }
    let mut part = request.clone();
    let mut judged = policy::Judged::new(&mut index, &request.policy);
    for requirement in &mut part.requirements {
        judged.strike(&mut requirement.dep);
    }
    let first = checked(&part, names, &mut judged, now, prefer)?;
    let solution = match &first.outcome {
        Ok(solution) if judged.struck => solution,
        _ => return Ok(first),
    };
    let mut prefer = prefer.clone();
    prefer.keep(&part, solution);
    let mut whole = request.clone();
    (whole.policy.denied, whole.policy.features) = Default::default();
    let mut second = checked(&whole, names, index, now, &prefer)?;
    second.stats += first.stats;
    Ok(second)
}

/// One solve of `request`, and the check of its answer.
fn checked(
    request: &ResolveRequest,
    names: &Names,
    index: impl Index,
    now: i64,
    prefer: &Prefer,
) -> Result<Resolution, Stop> {
    let started = Instant::now();
    let mut index = Timed {
        index,
        spent: Duration::ZERO,
    };
    let mut encoding = encode::Encoding::new(request, names, &mut index, now, prefer);
    let mut solve = solve::solve(&mut encoding)?;
    solve.stats.requests = encoding.requests();
    let mut diagnostics = request.policy.expired(now);
    diagnostics.append(&mut encoding.warnings);
    let answer = match solve.outcome {
        Ok(values) => {
            drop(solve.incompatibilities);
            Ok(encoding.decided(&values))
        }
        Err(root) => Err(Conflict {
            root,
            subjects: encoding.subjects(),
            incompatibilities: solve.incompatibilities,
            facts: std::mem::take(&mut encoding.facts),
        }),
    };
    drop(encoding);
    let (solved, fetched) = (started.elapsed(), index.spent);
    let validator = validate::Validator::new(request, names, &mut index, now, prefer);
    let outcome = match answer {
        Ok(decided) => {
            let solution = validator.solution(&decided)?;
            diagnostics.extend(request.duplicates(&names.read(), &solution, now));
            Ok(solution)
        }
        Err(conflict) => {
            validator.conflict(&conflict)?;
            Err(conflict)
        }
    };
    solve.stats.fetch = index.spent;
    solve.stats.solve = solved.saturating_sub(fetched);
    let validated = started.elapsed().saturating_sub(solved);
    solve.stats.validate = validated.saturating_sub(index.spent.saturating_sub(fetched));
    Ok(Resolution {
        outcome,
        stats: solve.stats,
        diagnostics,
    })
}

/// An index that adds up the time of each read, which is the fetch time of a resolve.
struct Timed<I> {
    index: I,
    spent: Duration,
}

impl<I: Index> Index for Timed<I> {
    fn versions(&mut self, source: &Source, name: Sym) -> Result<Arc<Versions>, Diagnostic> {
        let started = Instant::now();
        let versions = self.index.versions(source, name);
        self.spent += started.elapsed();
        versions
    }
    fn want(&mut self, written: Written<'_>) {
        self.index.want(written);
    }
}

/// The release that a `rust-version` or a `subrosa-version` names: `1.85` is `1.85.0`.
pub(crate) fn release(text: &str) -> Option<Version> {
    match text.matches('.').count() {
        1 => Version::parse(&format!("{text}.0")).ok(),
        _ => Version::parse(text).ok(),
    }
}

impl Persist for ResolveRequest {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.roots.encode(e);
        self.requirements.encode(e);
        self.removed.encode(e);
        self.patches.encode(e);
        self.policy.encode(e);
        self.targets.encode(e);
        self.registries.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let mut request = Self {
            roots: Persist::decode(d)?,
            requirements: Persist::decode(d)?,
            removed: Persist::decode(d)?,
            patches: Persist::decode(d)?,
            policy: Persist::decode(d)?,
            targets: Persist::decode(d)?,
            registries: Persist::decode(d)?,
            indexes: Vec::new(),
        };
        request.indexes = indexes(&request.registries);
        Some(request)
    }
}

persist!(Member {
    name,
    dir,
    links,
    rust_version,
    version
});

impl Persist for Requirement {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.id.manifest.encode(e);
        self.id.path.encode(e);
        self.entry.encode(e);
        e.u32(self.member);
        self.dep.encode(e);
        self.targets.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            id: Key {
                manifest: Persist::decode(d)?,
                path: Persist::decode(d)?,
            },
            entry: Persist::decode(d)?,
            member: d.u32()?,
            dep: Persist::decode(d)?,
            targets: Persist::decode(d)?,
        })
    }
}

impl Persist for Candidate {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.name.encode(e);
        self.version.encode(e);
        self.source.encode(e);
        self.deps.encode(e);
        self.features.encode(e);
        self.links.encode(e);
        self.rust_version.encode(e);
        self.yanked.encode(e);
        self.checksum.encode(e);
        self.published.encode(e);
        self.unsupported.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            name: Persist::decode(d)?,
            version: Persist::decode(d)?,
            source: Persist::decode(d)?,
            deps: Persist::decode(d)?,
            features: Persist::decode(d)?,
            links: Persist::decode(d)?,
            rust_version: Persist::decode(d)?,
            yanked: Persist::decode(d)?,
            checksum: Persist::decode(d)?,
            published: Persist::decode(d)?,
            unsupported: Persist::decode(d)?,
            log: Logged::Unchecked,
            pinned: None,
        })
    }
}

impl Persist for Policy {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.str(self.duplicates);
        e.u64(self.min_publish_age);
        self.allow.encode(e);
        self.denied.encode(e);
        self.features.encode(e);
        self.judged.encode(e);
        self.msrv.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            duplicates: d.word(DUPLICATES)?,
            min_publish_age: d.u64()?,
            allow: Persist::decode(d)?,
            denied: Persist::decode(d)?,
            features: Persist::decode(d)?,
            judged: Persist::decode(d)?,
            msrv: Persist::decode(d)?,
            toolchain: None,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
