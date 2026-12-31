//! Compares the resolver of subrosa with the pinned Cargo on a checkout of the crates.io index, in process.
//!
//! A root is one version as a member: each dependency, of each table, with each feature on (`ResolveOpts::everything`
//! for Cargo). subrosa resolves it under `deny-public`, with no MSRV bound and no publish age, as Cargo does here.
//! Without a list of roots, each crate gives the version that it published last and did not yank. Each line of the
//! index must also read as Cargo reads it.
//!
//! Each root gets these answers:
//!
//! 1. The graph of subrosa.
//! 2. The graph of Cargo: each package that a build uses. Its lock can hold more packages.
//! 3. The graph of Buck2: Cargo resolves, and Reindeer first changes the requirements of the packages (`reindeer.rs`).
//! 4. The proof, when the first two graphs differ. Cargo reads the graph of subrosa as a lock, and it must give the same
//!    graph for compatibility. The native outcome stays separate from that verdict.
//!
//! The parent process reads the index, then forks worker processes that share it. A resolve has no deadline of its
//! own, so the parent ends each worker whose resolve runs past the bound. The next worker of the slot finishes that
//! root without that answer.
//!
//! The report writes one JSON line for each root to `<output>/roots.jsonl`, and `<output>/summary.json`.

use std::{
    alloc::Layout,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use crate::{graph, reindeer};
use cargo::{
    GlobalContext,
    resolver::{self, ResolveOpts, ResolveVersion, VersionPreferences},
    sources::{IndexSummary, source::QueryKind},
    util::{CargoResult, OptVersionReq, VersionReqMatchMode, interning::InternedString},
    workspace::{Dependency, FeatureValue, PackageId, Registry, SourceId, Summary, dependency::DepKind},
};
use cargo_util_schemas::index::IndexPackage;
use serde_json::{Value, json};
use subrosa::{
    diagnostic::Diagnostic,
    model::{Joining, Names, Sym, hash::FastMap},
    project::{self, DepClass, Entry},
    resolve::{self, Candidate, Index, Key, Member, Policy, Requirement, ResolveRequest, Stop, Versions},
};

/// What a run of the campaign takes.
pub struct Options {
    pub index: PathBuf,
    pub output: PathBuf,
    pub threads: usize,
    /// A file with the roots, one `name version` in each line.
    pub roots: Option<PathBuf>,
    /// Whether each row also holds the complete graphs.
    pub graphs: bool,
    /// The longest time of one resolve.
    pub bound: Duration,
}

/// The roots that one worker resolves before a new fork takes its slot. Each reference count that a worker changes
/// copies a page of the snapshot, so a worker that lives long copies most of it.
const ROOTS_PER_WORKER: usize = 1000;

/// The answer of a resolve that ran past the bound.
const OVER: &str = "over the bound";

/// The answer of a resolve whose worker ended with no answer: a panic, or a kill by the kernel.
const STOPPED: &str = "stopped";

/// The mode of a worker that writes the line of its root. The parent never ends a worker in it. The answers of a root
/// have the modes below it.
const WRITE: u64 = 4;

/// The state of a slot whose worker the parent ends.
const CLAIMED: u64 = u64::MAX;

/// The versions of the snapshot: for subrosa, each candidate of each name, and for Cargo, each summary that is not
/// yanked.
struct Snapshot {
    names: Names,
    sr: FastMap<Sym, Arc<Versions>>,
    cargo: FastMap<InternedString, Vec<Summary>>,
    /// The summaries as Reindeer gives them to Cargo. Both maps share a summary that its rule keeps.
    buck2: FastMap<InternedString, Vec<Summary>>,
    roots: Vec<(Sym, usize)>,
    /// Each line that Cargo and subrosa read otherwise.
    index: Vec<String>,
}

/// The versions of the snapshot for subrosa, as an index.
struct Files<'s>(&'s FastMap<Sym, Arc<Versions>>);

impl Index for Files<'_> {
    fn versions(&mut self, _: &subrosa::project::Source, name: Sym) -> Result<Arc<Versions>, Diagnostic> {
        Ok(self
            .0
            .get(&name)
            .map_or_else(|| Arc::new(Versions::new(Vec::new())), Arc::clone))
    }
}

/// The versions of the snapshot for Cargo, as a registry.
struct Summaries<'s> {
    all: &'s FastMap<InternedString, Vec<Summary>>,
    /// The graph that Cargo reads as a lock.
    lock: Option<&'s Value>,
}

impl Registry for Summaries<'_> {
    async fn query(&self, dep: &Dependency, kind: QueryKind, f: &mut dyn FnMut(IndexSummary)) -> CargoResult<()> {
        let matched = |summary: &&Summary| match kind {
            QueryKind::Exact | QueryKind::RejectedVersions => dep.matches(summary, VersionReqMatchMode::Default),
            QueryKind::AlternativeNames | QueryKind::Normalized => true,
        };
        for summary in (self.all.get(&dep.package_name()).into_iter().flatten()).filter(matched) {
            let summary = match self.lock {
                None => summary.clone(),
                Some(lock) => match graph::records(lock).get(&graph::identity(summary.package_id())) {
                    Some(record) => settled(summary, &record["edges"])?,
                    None => continue,
                },
            };
            f(IndexSummary::Candidate(summary));
        }
        Ok(())
    }

    fn describe_source(&self, _: SourceId) -> String {
        String::new()
    }

    fn is_replaced(&self, _: SourceId) -> bool {
        false
    }
}

fn crates_io() -> SourceId {
    SourceId::crates_io_maybe_sparse_http(&GlobalContext::default().expect("a global context")).expect("crates.io")
}

/// The source of each root for Cargo: another registry, so a root never meets its own version.
fn other() -> SourceId {
    use cargo::util::IntoUrl;
    SourceId::for_registry(&"https://other.example.com".into_url().expect("a URL")).expect("a source")
}

/// Each index file of the checkout `dir`: each file but `config.json` and those under a directory whose name starts
/// with a dot.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("a readable index") {
            let entry = entry.expect("each index entry must be readable");
            let path = entry.path();
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else if name != "config.json" {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The summary that Cargo makes of a line, as `index_package_to_summary` makes it, or `None` for an invalid one.
fn summary(package: IndexPackage<'_>, source: SourceId) -> Option<Summary> {
    // A schema version above 2 is `IndexSummary::Unsupported`, never a candidate.
    if package.v.unwrap_or(1) > 2 {
        return None;
    }
    let id = PackageId::new(package.name.as_ref().into(), package.vers, source);
    let mut deps = Vec::new();
    for dep in package.deps {
        let name = dep.package.as_deref().unwrap_or(&dep.name);
        let mut parsed = Dependency::parse(name, Some(&dep.req), source).ok()?;
        if dep.package.is_some() {
            parsed.set_explicit_name_in_toml(dep.name.as_ref());
        }
        let kind = match dep.kind.as_deref().unwrap_or("") {
            "dev" => DepKind::Development,
            "build" => DepKind::Build,
            _ => DepKind::Normal,
        };
        let platform = match dep.target.as_deref() {
            Some(target) => Some(target.parse().ok()?),
            None => None,
        };
        let features: Vec<String> = dep
            .features
            .iter()
            .filter(|f| !f.is_empty())
            .map(|f| f.to_string())
            .collect();
        if dep.artifact.is_some() {
            return None;
        }
        parsed
            .set_optional(dep.optional)
            .set_default_features(dep.default_features)
            .set_features(features)
            .set_platform(platform)
            .set_kind(kind);
        deps.push(parsed);
    }
    let mut features = package.features;
    for (name, entries) in package.features2.unwrap_or_default() {
        features.entry(name).or_default().extend(entries);
    }
    let features: BTreeMap<InternedString, Vec<InternedString>> = (features.into_iter())
        .map(|(name, entries)| {
            (
                name.as_ref().into(),
                entries.iter().map(|entry| entry.as_ref().into()).collect(),
            )
        })
        .collect();
    let links: Option<InternedString> = package.links.as_deref().map(Into::into);
    Summary::new(id, deps, &features, links, package.rust_version).ok()
}

/// `summary` as Cargo reads it with a lock of `edges`: each dependency takes the version of its edge. It has no weak
/// feature `x?/f` whose dependency `x` is off. Cargo also locks a package for such a feature, and that package can
/// conflict with one that a build uses. When no other feature names `x`, the dependency goes too, because Cargo refuses
/// an optional dependency that no feature names.
fn settled(summary: &Summary, edges: &Value) -> CargoResult<Summary> {
    let off = |value: &FeatureValue| match value {
        FeatureValue::DepFeature { dep_name, weak, .. } => {
            *weak && !graph::items(edges).any(|edge| edge[0] == dep_name.as_str())
        }
        _ => false,
    };
    let summary = summary.clone().map_dependencies(|mut dep| {
        let bound = graph::items(edges).find(|edge| graph::binds(edge, &dep));
        if let Some((_, version)) = bound.and_then(|edge| edge[3].as_str()?.split_once(' ')) {
            let version = version.parse().expect("the version of a package");
            let package = PackageId::new(dep.package_name(), version, dep.source_id());
            dep.lock_to(package, VersionReqMatchMode::Default);
        }
        dep
    });
    if !summary.features().values().flatten().any(off) {
        return Ok(summary);
    }
    let mut features = summary.features().clone();
    for values in features.values_mut() {
        values.retain(|value| !off(value));
    }
    let named: BTreeSet<_> = (features.values().flatten())
        .filter_map(|value| match value {
            FeatureValue::Dep { dep_name } | FeatureValue::DepFeature { dep_name, .. } => Some(*dep_name),
            FeatureValue::Feature(_) => None,
        })
        .collect();
    let deps = (summary.dependencies().iter())
        .filter(|dep| !dep.is_optional() || named.contains(&dep.name_in_toml()))
        .cloned()
        .collect();
    let features = (features.iter())
        .map(|(&name, values)| (name, values.iter().map(|value| value.to_string().into()).collect()))
        .collect();
    let version = summary.rust_version().cloned();
    Summary::new(summary.package_id(), deps, &features, summary.links(), version)
}

/// `summary` as Reindeer gives it to Cargo.
fn narrowed(summary: &Summary) -> Summary {
    let narrow = |dep: &Dependency| match dep.kind() {
        DepKind::Development => None,
        _ => reindeer::narrow(&dep.version_req().to_string()),
    };
    if summary.dependencies().iter().all(|dep| narrow(dep).is_none()) {
        return summary.clone();
    }
    summary.clone().map_dependencies(|mut dep| {
        if let Some(req) = narrow(&dep) {
            let req = req.parse().expect("Cargo reads each requirement that the rule writes");
            dep.set_version_req(OptVersionReq::Req(req));
        }
        dep
    })
}

/// Reads the snapshot, compares each line with the reading of Cargo, and selects the roots.
fn load(options: &Options) -> io::Result<Snapshot> {
    let listed: Option<BTreeSet<String>> = match &options.roots {
        Some(path) => Some(fs::read_to_string(path)?.lines().map(str::to_owned).collect()),
        None => None,
    };
    let graph = subrosa::sys::rt::Runtime::new()
        .expect("a runtime")
        .run(async |runtime| runtime.graph().clone());
    let names = Names::new(&graph);
    let source = crates_io();
    let (mut sr, mut cargo, mut buck2) = (FastMap::default(), FastMap::default(), FastMap::default());
    let (mut roots, mut eligible, mut index) = (Vec::new(), 0, Vec::new());
    // A list needs every possible version of a dependency, including optional and renamed ones.
    // Only a root activates its development dependencies. Never use an index entry as a filesystem path.
    let mut available = BTreeMap::new();
    let mut pending = files(&options.index);
    if let Some(listed) = &listed {
        for path in pending.drain(..) {
            let name = path.file_name().expect("an index file").to_string_lossy();
            available.insert(name.to_ascii_lowercase(), path);
        }
        for root in listed {
            if let Some((name, _)) = root.split_once(' ')
                && let Some(path) = available.remove(&name.to_ascii_lowercase())
            {
                pending.push(path);
            }
        }
    }
    pending.reverse();
    while let Some(path) = pending.pop() {
        let text = fs::read_to_string(&path)?;
        let (mut candidates, joining) = (Vec::new(), Joining::new(&names));
        // The roots of this file: each listed version, or the last version that is not yanked.
        let mut selected = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let mut differs = |reason: &str| {
                let relative = path.strip_prefix(&options.index).unwrap_or(&path);
                index.push(format!("{}:{}: {reason}", relative.display(), number + 1));
            };
            let read = subrosa::format::index::read(line.as_bytes());
            let expected = crate::view(line).to_string();
            if read.as_ref().map(crate::record).as_deref() != Some(expected.as_str())
                && !(read.is_none() && expected == "{\"error\":true}")
            {
                differs("Cargo and subrosa read different metadata");
            }
            let candidate = Candidate::read(&joining, "crates-io", line.as_bytes()).expect("the names take each name");
            let package = serde_json::from_str::<IndexPackage<'_>>(line).ok();
            let yanked = package.as_ref().is_some_and(|package| package.yanked.unwrap_or(false));
            if let Some(package) = package.as_ref().filter(|_| !yanked) {
                let root = format!("{} {}", package.name, package.vers);
                let is_root = listed.as_ref().is_none_or(|listed| listed.contains(&root));
                if listed.is_none() {
                    selected.clear();
                }
                if is_root {
                    selected.push(package.vers.to_string());
                }
                for dep in &package.deps {
                    let name = dep.package.as_deref().unwrap_or(&dep.name);
                    if (is_root || dep.kind.as_deref() != Some("dev"))
                        && let Some(path) = available.remove(&name.to_ascii_lowercase())
                    {
                        pending.push(path);
                    }
                }
            }
            let key: Option<InternedString> = package.as_ref().map(|package| package.name.as_ref().into());
            let summary = package.and_then(|package| summary(package, source));
            if let Some(candidate) = candidate {
                if candidate.unsupported.is_none() != summary.is_some() {
                    differs(candidate.unsupported.as_deref().unwrap_or("Cargo makes no summary"));
                }
                candidates.push(candidate);
            }
            if let (Some(key), Some(summary), false) = (key, summary, yanked) {
                buck2.entry(key).or_insert_with(Vec::new).push(narrowed(&summary));
                cargo.entry(key).or_insert_with(Vec::new).push(summary);
            }
        }
        eligible += selected.len();
        let Some(name) = candidates.first().map(|candidate| candidate.name) else {
            continue;
        };
        // The record of the file, made once, as the index of subrosa makes it for each resolve that reads the file.
        let versions = Versions::new(candidates);
        let selected = selected.iter().filter_map(|version| {
            (versions.candidates().iter()).position(|candidate| candidate.version.to_string() == *version)
        });
        roots.extend(selected.map(|at| (name, at)));
        sr.insert(name, Arc::new(versions));
    }
    let requested = listed.map_or(eligible, |listed| listed.len());
    if requested == 0 || requested != eligible || requested != roots.len() {
        return Err(io::Error::other(format!(
            "expected {requested} roots, index has {eligible} eligible, subrosa read {}",
            roots.len()
        )));
    }
    Ok(Snapshot {
        names,
        sr,
        cargo,
        buck2,
        roots,
        index,
    })
}

/// The request of `root` as a member: each of its dependencies, of each table, with each feature on.
fn request(root: &Candidate, names: &Names) -> ResolveRequest {
    // A named feature can hide an optional dependency's implicit feature. Only `dep:x` activates that edge.
    let optional: BTreeSet<_> = root
        .features
        .iter()
        .flat_map(|feature| &feature.enables)
        .filter_map(
            |&entry| match Entry::read(names, entry).expect("the names take each name") {
                Entry::Dep(dep) => Some(dep),
                _ => None,
            },
        )
        .collect();
    let mut requirements: Vec<Requirement> = (root.deps.iter())
        .filter(|dep| !dep.spec().optional || optional.contains(&dep.name))
        .filter(|dep| matches!(dep.target, project::Target::External(_)))
        .map(|dep| {
            let table = match dep.class {
                DepClass::Normal => "deps",
                DepClass::Build => "build-deps",
                DepClass::Test => "test-deps",
            };
            let key = Key {
                manifest: "subrosa.toml".to_owned(),
                path: format!("{table}.{}", names.read().text(dep.name)),
            };
            Requirement {
                entry: key.path.clone(),
                id: key,
                member: 0,
                dep: dep.clone(),
                targets: None,
            }
        })
        .collect();
    // Each feature is on, so each entry `x/f` asks each requirement `x` for `f`.
    for &entry in root.features.iter().flat_map(|feature| &feature.enables) {
        let text = names.read().text(entry).to_owned();
        if let Entry::Weak(dep, wanted) = Entry::parse(&text) {
            let intern = |name| names.intern(name).expect("the names take each name");
            let (dep, wanted) = (intern(dep), intern(wanted));
            for requirement in requirements
                .iter_mut()
                .filter(|requirement| requirement.dep.name == dep)
            {
                let spec = requirement.dep.spec.get_or_insert_with(Box::default);
                if !spec.features.contains(&wanted) {
                    spec.features.push(wanted);
                }
            }
        }
    }
    ResolveRequest {
        roots: vec![Member {
            name: root.name,
            dir: PathBuf::new(),
            links: root.links,
            rust_version: None,
            version: None,
        }],
        requirements,
        removed: Vec::new(),
        patches: Vec::new(),
        policy: Policy::new("deny-public", 0),
        targets: Vec::new(),
        registries: Vec::new(),
        indexes: Vec::new(),
    }
}

/// What one resolve gives.
struct Answer {
    /// The build graph, or why there is none.
    graph: Result<Value, String>,
    /// The result before Cargo tries to read a different graph as a lock.
    outcome: &'static str,
    /// How many packages the lock holds that no build uses.
    unused: usize,
    time: Duration,
}

impl Answer {
    /// Keeps at most 2,048 bytes of `reason`, in one line. It can hold the dependency chain of a conflict.
    fn failed(reason: &str, time: Duration) -> Self {
        let mut reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        if reason.len() > 2048 {
            reason.truncate(reason.floor_char_boundary(2045));
            reason.push('…');
        }
        Self {
            graph: Err(reason),
            outcome: "errors",
            unused: 0,
            time,
        }
    }

    /// The part of the row that holds this answer. A copy is each version of a package after its first one.
    fn row(&self) -> Value {
        let us = subrosa::sys::rt::micros(self.time);
        match &self.graph {
            Ok(graph) => {
                let packages = graph::records(graph).len();
                json!({"packages": packages, "copies": copies(graph), "unused": self.unused, "us": us})
            }
            Err(reason) => json!({"error": reason, "us": us}),
        }
    }
}

fn copies(graph: &Value) -> usize {
    let packages = graph::records(graph);
    let names: BTreeSet<_> = packages.keys().filter_map(|id| id.split(' ').next()).collect();
    packages.len() - names.len()
}

fn sr(snapshot: &Snapshot, root: &Candidate) -> Answer {
    if let Some(reason) = &root.unsupported {
        return Answer {
            outcome: "unsupported",
            ..Answer::failed(&format!("unsupported: {reason}"), Duration::ZERO)
        };
    }
    let (names, request) = (&snapshot.names, request(root, &snapshot.names));
    let start = Instant::now();
    let prefer = resolve::Prefer::default();
    let resolution = resolve::resolve(&request, names, Files(&snapshot.sr), 0, &prefer);
    let time = start.elapsed();
    let failed = |stop| match stop {
        Stop::Failed(error) => Answer::failed(&format!("{} {}", error.code, error.message), time),
        Stop::Interrupted => Answer::failed("interrupted", time),
    };
    match resolution.map(|resolution| resolution.outcome) {
        // The proof shows that a build uses each package.
        Ok(Ok(solution)) => Answer {
            outcome: "graphs",
            graph: Ok(graph::sr(&solution, &request, names)),
            unused: 0,
            time,
        },
        Ok(Err(conflict)) => {
            resolve::explain(&request, names, Files(&snapshot.sr), 0, &prefer, &conflict)
                .map_or_else(failed, |report| Answer {
                    outcome: "conflicts",
                    ..Answer::failed(&report.lines.join("\n"), time)
                })
        }
        Err(stop) => failed(stop),
    }
}

/// The answer of Cargo for `root` from the packages of `summaries`.
fn cargo(snapshot: &Snapshot, gctx: &GlobalContext, root: &Candidate, summaries: &Summaries<'_>) -> Answer {
    let name: InternedString = snapshot.names.read().text(root.name).into();
    let summary = (snapshot.cargo.get(&name).into_iter().flatten())
        .find(|summary| summary.version().to_string() == root.version.to_string())
        .cloned();
    let Some(summary) = summary else {
        return Answer::failed("invalid in Cargo", Duration::ZERO);
    };
    let id = summary.package_id().with_source_id(other());
    let summary = match summaries.lock {
        Some(lock) => settled(&summary, &lock["roots"]).expect("the features of a summary"),
        None => summary,
    };
    let start = Instant::now();
    let resolve = resolver::resolve(
        &[(summary.override_id(id), ResolveOpts::everything())],
        &[],
        summaries,
        &VersionPreferences::default(),
        ResolveVersion::with_rust_version(None),
        gctx,
    );
    let time = start.elapsed();
    match resolve {
        Ok(resolve) => {
            let graph = graph::cargo(&resolve, id);
            let locked = resolve.iter().filter(|&package| package != id);
            let unused = locked.filter(|&package| !graph::records(&graph).contains_key(&graph::identity(package)));
            Answer {
                unused: unused.count(),
                graph: Ok(graph),
                outcome: "graphs",
                time,
            }
        }
        Err(error) => Answer::failed(&format!("{error:#}"), time),
    }
}

/// What the parent knows of the worker process of one slot. Each side changes it with atomics only.
#[derive(Default)]
struct Slot {
    /// The index of the root in work, plus one, or 0.
    root: AtomicU64,
    /// Active resolve and start time packed into one word for atomic parent claims. Stores campaign-relative
    /// microseconds times eight, plus a `line` mode index or `WRITE`. `CLAIMED` once the parent ends the worker.
    state: AtomicU64,
    /// The modes of the root in work that went over the bound, as bits.
    over: AtomicU64,
    /// The modes of the root in work whose worker stopped, as bits.
    stopped: AtomicU64,
}

impl Slot {
    /// Marks `mode` as started. False when the parent has claimed the slot to end its worker.
    fn mark(&self, mode: u64, start: Instant) -> bool {
        let state = self.state.load(SeqCst);
        // The parent claims a slot with an exchange from the same value, so only one side wins.
        state != CLAIMED
            && (self.state)
                .compare_exchange(state, subrosa::sys::rt::elapsed(start) << 3 | mode, SeqCst, SeqCst)
                .is_ok()
    }

    /// The answer of `mode` that an earlier worker of the slot found, if it went over the bound or stopped.
    fn earlier(&self, mode: usize, bound: Duration) -> Option<Answer> {
        let bit = 1 << mode;
        if self.over.load(SeqCst) & bit != 0 {
            Some(Answer {
                outcome: "timeouts",
                ..Answer::failed(OVER, bound)
            })
        } else if self.stopped.load(SeqCst) & bit != 0 {
            Some(Answer::failed(STOPPED, Duration::ZERO))
        } else {
            None
        }
    }
}

/// The report line of the root at `at`, or `None` when the parent claims the slot first.
fn line(
    snapshot: &Snapshot,
    gctx: &GlobalContext,
    options: &Options,
    at: usize,
    slot: &Slot,
    start: Instant,
) -> Option<String> {
    let (name, index) = snapshot.roots[at];
    let root = &snapshot.sr[&name].candidates()[index];
    let answer = |mode: usize, resolve: &dyn Fn() -> Answer| match slot.earlier(mode, options.bound) {
        Some(answer) => Some(answer),
        None => slot.mark(mode as u64, start).then(resolve),
    };
    let from = |all, lock| cargo(snapshot, gctx, root, &Summaries { all, lock });
    let mut mine = answer(0, &|| sr(snapshot, root))?;
    let native = mine.outcome;
    let theirs = [
        ("cargo", answer(1, &|| from(&snapshot.cargo, None))?),
        ("buck2", answer(2, &|| from(&snapshot.buck2, None))?),
    ];
    if let Ok(graph) = &mine.graph
        && theirs[0].1.graph.as_ref() != Ok(graph)
    {
        let proof = answer(3, &|| from(&snapshot.cargo, Some(graph)))?;
        if proof.graph.as_ref() != Ok(graph) {
            let other = |other| format!("It gives another graph, with {:?}", graph::only(&other, graph));
            let reason = proof.graph.map_or_else(|reason| reason, other);
            mine = Answer::failed(&format!("Cargo refuses the graph. {reason}"), mine.time);
        }
    }
    let mut row = json!({
        "root": format!("{} {}", snapshot.names.read().text(name), root.version),
        "sr": mine.row(),
        "native": native,
    });
    for (tool, theirs) in &theirs {
        let mut against = theirs.row();
        against["group"] = json!(match (&mine.graph, &theirs.graph) {
            (Ok(a), Ok(b)) if a == b => "same",
            (Ok(a), Ok(b)) => {
                against["older"] = json!(graph::older(a, b));
                against["only"] = json!({"sr": graph::only(a, b), *tool: graph::only(b, a)});
                match copies(a).cmp(&copies(b)) {
                    Ordering::Less => "fewerCopies",
                    Ordering::Equal => "otherVersions",
                    Ordering::Greater => "moreCopies",
                }
            }
            (Ok(_), Err(_)) => "onlySr",
            (Err(_), Ok(_)) => "onlyOther",
            (Err(_), Err(_)) => "neither",
        });
        row[*tool] = against;
    }
    if options.graphs {
        for (tool, answer) in theirs
            .iter()
            .map(|(tool, answer)| (*tool, answer))
            .chain([("sr", &mine)])
        {
            row[tool]["graph"] = json!(answer.graph.as_ref().ok());
        }
    }
    slot.mark(WRITE, start).then(|| format!("{row}\n"))
}

/// One worker process: the root that its slot holds from an earlier worker, then new roots, up to `ROOTS_PER_WORKER`.
fn work(snapshot: &Snapshot, options: &Options, start: Instant, next: &AtomicU64, slot: &Slot, mut report: &File) {
    let gctx = GlobalContext::default().expect("a global context");
    for _ in 0..ROOTS_PER_WORKER {
        if slot.root.load(SeqCst) == 0 {
            let at = next.fetch_add(1, SeqCst);
            if at >= snapshot.roots.len() as u64 {
                return;
            }
            slot.over.store(0, SeqCst);
            slot.stopped.store(0, SeqCst);
            slot.root.store(at + 1, SeqCst);
        }
        let at = slot.root.load(SeqCst) as usize - 1;
        let Some(line) = line(snapshot, &gctx, options, at, slot, start) else {
            return;
        };
        // The report is open to append, so the line of each worker is one write at the end of the file.
        report.write_all(line.as_bytes()).expect("the report writes");
        slot.root.store(0, SeqCst);
    }
}

fn layout<T>(len: usize) -> io::Result<Layout> {
    Layout::array::<T>(len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "shared mapping exceeds the address space"))
}

/// `len` zeroed values of `T` in a mapping that each forked worker shares with the parent.
/// The mapping lives as long as the process.
///
/// # Safety
///
/// Zero bytes must represent a valid `T`.
unsafe fn shared<T>(len: usize) -> io::Result<&'static [T]> {
    if len == 0 {
        return Ok(&[]);
    }
    let layout = layout::<T>(len)?;
    assert_ne!(layout.size(), 0, "shared mapping needs nonzero elements");
    let flags = libc::MAP_SHARED | libc::MAP_ANON;
    // SAFETY: a new anonymous mapping, which no other code uses.
    let at = unsafe {
        libc::mmap(
            ptr::null_mut(),
            layout.size(),
            libc::PROT_READ | libc::PROT_WRITE,
            flags,
            -1,
            0,
        )
    };
    if at == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let at = at.cast::<T>();
    assert!(!at.is_null() && at.is_aligned(), "shared mapping has invalid alignment");
    // SAFETY: the checked layout bounds the allocation and slice size. The pointer is nonnull and aligned.
    // The caller guarantees zero validity, and the mapping is never unmapped.
    Ok(unsafe { std::slice::from_raw_parts(at, len) })
}

/// Forks a worker process that runs `work`, then exits.
fn fork(work: impl FnOnce()) -> libc::pid_t {
    // SAFETY: the parent runs one thread, so the child gets a whole copy of each lock and of the allocator.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", io::Error::last_os_error());
    if pid == 0 {
        let code = match panic::catch_unwind(AssertUnwindSafe(work)) {
            Ok(()) => 0,
            Err(_) => 101,
        };
        // SAFETY: `_exit` ends the child at once, so no code of the parent runs in it.
        unsafe { libc::_exit(code) }
    }
    pid
}

/// `None` while the worker `pid` runs, else whether it exited with 0.
fn ended(pid: libc::pid_t) -> Option<bool> {
    let mut status = 0;
    // SAFETY: `pid` is a child of this process that no other wait reaps.
    let waited = unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) };
    assert!(waited >= 0, "waitpid: {}", io::Error::last_os_error());
    (waited != 0).then(|| libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0)
}

fn kill(pid: libc::pid_t) {
    // SAFETY: `pid` is a child of this process that no wait has reaped, so no other process has its number.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

/// Resolves each root in `options.threads` worker processes.
fn supervise(snapshot: &Snapshot, options: &Options, report: &File, slots: &[Slot], next: &AtomicU64) {
    let start = Instant::now();
    // The worker of each slot, and the mode in which the parent ended it at the bound. The parent never waits for
    // workers it terminates. Snapshot-mapping processes can take seconds to exit, leaving other slots unchecked
    // during waits.
    let mut workers: Vec<Option<(libc::pid_t, Option<u64>)>> = vec![None; slots.len()];
    let (mut stopped, mut shown) = (0, Instant::now());
    loop {
        let left = next.load(SeqCst) < snapshot.roots.len() as u64;
        for (slot, worker) in slots.iter().zip(&mut workers) {
            if worker.is_none() && (left || slot.root.load(SeqCst) != 0) {
                slot.state.store(subrosa::sys::rt::elapsed(start) << 3, SeqCst);
                *worker = Some((fork(|| work(snapshot, options, start, next, slot, report)), None));
            }
        }
        if workers.iter().all(Option::is_none) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
        for (slot, worker) in slots.iter().zip(&mut workers) {
            let Some((pid, mut claimed)) = *worker else {
                continue;
            };
            let state = slot.state.load(SeqCst);
            let late = state != CLAIMED
                && state & 7 != WRITE
                && subrosa::sys::rt::elapsed(start).saturating_sub(state >> 3)
                    > subrosa::sys::rt::micros(options.bound);
            if claimed.is_none()
                && slot.root.load(SeqCst) != 0
                && late
                && slot.state.compare_exchange(state, CLAIMED, SeqCst, SeqCst).is_ok()
            {
                kill(pid);
                claimed = Some(state & 7);
                *worker = Some((pid, claimed));
            }
            let Some(clean) = ended(pid) else {
                continue;
            };
            *worker = None;
            if slot.root.load(SeqCst) == 0 {
                assert!(clean, "a worker failed outside a root");
                continue;
            }
            // The worker ended within a root, so the next worker of the slot finishes it without this mode.
            match claimed {
                Some(mode) => slot.over.fetch_or(1 << mode, SeqCst),
                None => slot.stopped.fetch_or(1 << (slot.state.load(SeqCst) & 7), SeqCst),
            };
            stopped += 1;
        }
        if shown.elapsed() > Duration::from_secs(60) {
            let started = next.load(SeqCst).min(snapshot.roots.len() as u64);
            let minutes = start.elapsed().as_secs() / 60;
            println!(
                "{started} of {} roots started, {stopped} resolves stopped, {minutes} min",
                snapshot.roots.len()
            );
            shown = Instant::now();
        }
    }
}

/// Writes the report. The run is complete when each root has a row, so the reader of the report counts them.
pub fn run(options: &Options) -> io::Result<()> {
    if options.threads == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a campaign needs at least one worker",
        ));
    }
    layout::<Slot>(options.threads)?;
    let start = Instant::now();
    let snapshot = load(options)?;
    let (roots, loaded) = (snapshot.roots.len(), start.elapsed().as_secs());
    println!(
        "loaded {roots} roots in {loaded} s. {} lines read otherwise",
        snapshot.index.len()
    );
    let workers = options.threads.min(roots);
    // SAFETY: `Slot` and `AtomicU64` accept zero bytes. Allocate before replacing a report.
    let (slots, next) = unsafe { (shared::<Slot>(workers)?, &shared::<AtomicU64>(1)?[0]) };
    fs::create_dir_all(&options.output)?;
    let path = options.output.join("roots.jsonl");
    fs::write(&path, "")?;
    let report = File::options().append(true).open(&path)?;
    supervise(&snapshot, options, &report, slots, next);
    println!("resolved in {} s", start.elapsed().as_secs() - loaded);
    let versions = json!({"sr": subrosa::VERSION, "cargo": cargo::version().to_string(), "buck2": reindeer::VERSION});
    let summary = json!({"selected": roots, "index": snapshot.index, "versions": versions});
    fs::write(options.output.join("summary.json"), summary.to_string())
}
