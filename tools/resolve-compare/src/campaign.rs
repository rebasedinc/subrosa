//! Campaign 6.5. Resolves every published snapshot version as root using subrosa and pinned Cargo
//! in-process, as `pubgrub-crates-benchmark` does.
//!
//! A root is the version as a member: each dependency, of each table, with each feature on (`ResolveOpts::everything`
//! for Cargo). subrosa resolves it under `deny-public`, with no MSRV bound and no publish age, as Cargo does here. Also
//! resolves under `deny` and the root's `rust-version` bound. Counts selections changed by each subrosa rule. The
//! validator of subrosa checks each answer. Each line of the snapshot must also read as Cargo reads it. The
//! answer of Cargo is each package that a build uses, and a rule counts the roots whose lock of Cargo holds more.
//!
//! The parent process reads the snapshot, then forks worker processes that share it. A resolve has no deadline of its
//! own, so the parent ends each worker whose resolve runs past the bound. The next worker of the slot finishes that
//! root, and the root reports the mode that went over the bound.
//!
//! Times cover resolution through answer validation. Graph exports and signatures run after the timer stops.
//! Each graph names versions, sources, active features, dependency bindings, and root bindings.
//!
//! The report writes one JSON line for each root to `<output>/roots.jsonl`, and a summary to `<output>/summary.txt`.

use std::{
    alloc::Layout,
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use crate::graph;
use cargo::{
    GlobalContext,
    resolver::{self, ResolveOpts, ResolveVersion, VersionPreferences},
    sources::{IndexSummary, source::QueryKind},
    util::{CargoResult, VersionReqMatchMode, interning::InternedString},
    workspace::{Dependency, PackageId, Registry, SourceId, Summary, dependency::DepKind},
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
    /// Only roots whose name holds this text.
    pub filter: Option<String>,
    /// An exact list of `name version` roots for a qualification rerun.
    pub roots: Option<PathBuf>,
    /// Roots whose name holds this text resolve by subrosa alone, as in `pubgrub-crates-benchmark`, where Cargo takes
    /// hours on them.
    pub skip_cargo: Vec<String>,
    /// The longest time of one resolve. A root over 1 s is already a defect, so the bound only keeps the campaign
    /// moving.
    pub bound: Duration,
    /// When set, the campaign ends each worker after this time, and writes the summary of the roots that it resolved.
    pub minutes: Option<u64>,
}

/// The roots that one worker resolves before a new fork takes its slot. Each reference count that a worker changes
/// copies a page of the snapshot, so a worker that lives long copies most of it.
const ROOTS_PER_WORKER: usize = 1000;

/// The answer of a resolve that ran past the bound.
const OVER: &str = "over the bound";

/// The answer of a resolve whose worker ended with no answer: a panic, or a kill by the kernel.
const STOPPED: &str = "stopped";

/// The mode of a worker that writes the line of its root. The parent never ends a worker in it.
const WRITE: u64 = 4;

/// The state of a slot whose worker the parent ends.
const CLAIMED: u64 = u64::MAX;

/// The versions of the snapshot: for subrosa, each candidate of each name, and for Cargo, each summary that is not
/// yanked.
struct Snapshot {
    names: Names,
    sr: FastMap<Sym, Arc<Versions>>,
    cargo: FastMap<InternedString, Vec<Summary>>,
    roots: Vec<(Sym, usize)>,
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
struct Summaries<'s>(&'s FastMap<InternedString, Vec<Summary>>);

impl Registry for Summaries<'_> {
    async fn query(&self, dep: &Dependency, kind: QueryKind, f: &mut dyn FnMut(IndexSummary)) -> CargoResult<()> {
        for summary in self.0.get(&dep.package_name()).into_iter().flatten() {
            let matched = match kind {
                QueryKind::Exact | QueryKind::RejectedVersions => dep.matches(summary, VersionReqMatchMode::Default),
                QueryKind::AlternativeNames | QueryKind::Normalized => true,
            };
            if matched {
                f(IndexSummary::Candidate(summary.clone()));
            }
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
        for entry in fs::read_dir(&dir).expect("a readable index").flatten() {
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

/// Reads the snapshot and compares each parsed line with Cargo. Checks that versions are candidates of both resolvers
/// or neither (`candidacy`).
fn load(options: &Options, mismatches: &mut Vec<String>, candidacy: &mut Vec<String>) -> Snapshot {
    let selected: Option<BTreeSet<String>> = options.roots.as_ref().map(|path| {
        fs::read_to_string(path)
            .expect("the root list reads")
            .lines()
            .map(str::to_owned)
            .collect()
    });
    let graph = subrosa::sys::rt::Runtime::new()
        .expect("a runtime")
        .run(async |runtime| runtime.graph().clone());
    let names = Names::new(&graph);
    let source = crates_io();
    let (mut sr, mut cargo, mut roots) = (FastMap::default(), FastMap::default(), Vec::new());
    for path in files(&options.index) {
        let text = fs::read_to_string(&path).expect("a readable index file");
        let (mut candidates, joining) = (Vec::new(), Joining::new(&names));
        let mut name = None;
        for line in text.lines() {
            let read = subrosa::format::index::read(line.as_bytes());
            let expected = crate::view(line).to_string();
            if read.as_ref().map(crate::record).as_deref() != Some(expected.as_str())
                && !(read.is_none() && expected == "{\"error\":true}")
            {
                mismatches.push(format!("{}: {line}", path.display()));
            }
            let candidate = Candidate::read(&joining, "crates-io", line.as_bytes()).expect("the names take each name");
            let package = serde_json::from_str::<IndexPackage<'_>>(line).ok();
            let yanked = package.as_ref().is_some_and(|package| package.yanked.unwrap_or(false));
            let key: Option<InternedString> = package.as_ref().map(|package| package.name.as_ref().into());
            let summary = package.and_then(|package| summary(package, source));
            if let Some(candidate) = candidate {
                if candidate.unsupported.is_none() != summary.is_some() {
                    let reason = candidate.unsupported.as_deref().unwrap_or("Cargo makes no summary");
                    candidacy.push(format!("{}: {reason}: {line}", path.display()));
                }
                name = Some(candidate.name);
                candidates.push(candidate);
            }
            if let (Some(key), Some(summary), false) = (key, summary, yanked) {
                cargo.entry(key).or_insert_with(Vec::new).push(summary);
            }
        }
        let Some(name) = name else {
            continue;
        };
        let text = names.read().text(name).to_owned();
        // The record of the file, made once, as the index of subrosa makes it for each resolve that reads the file.
        let versions = Versions::new(candidates);
        if options
            .filter
            .as_ref()
            .is_none_or(|filter| text.contains(filter.as_str()))
        {
            let candidates = versions.candidates();
            roots.extend(
                (0..candidates.len())
                    .filter(|&at| !candidates[at].yanked)
                    .filter(|&at| {
                        selected
                            .as_ref()
                            .is_none_or(|selected| selected.contains(&format!("{text} {}", candidates[at].version)))
                    })
                    .map(|at| (name, at)),
            );
        }
        sr.insert(name, Arc::new(versions));
    }
    if let Some(selected) = selected {
        assert_eq!(roots.len(), selected.len(), "each requested root is present");
    }
    Snapshot {
        names,
        sr,
        cargo,
        roots,
    }
}

/// The request of `root` as a member: each of its dependencies, of each table, with each feature on.
fn request(root: &Candidate, names: &Names, deny: bool, msrv: bool) -> ResolveRequest {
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
    // The `msrv` solution leaves out the test tables.
    let mut requirements: Vec<Requirement> = (root.deps.iter())
        .filter(|dep| !(msrv && dep.class == DepClass::Test))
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
    let mut policy = Policy::new(if deny { "deny" } else { "deny-public" }, 0);
    policy.msrv = msrv
        .then_some(root.rust_version.clone())
        .flatten()
        .map(|version| (version, 0));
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
        policy,
        targets: Vec::new(),
        registries: Vec::new(),
        indexes: Vec::new(),
    }
}

/// What one resolve gives: each version, as `name version`, or the error, and its time and decisions.
#[derive(Debug)]
struct Answer {
    held: Result<BTreeSet<String>, String>,
    time: Duration,
    decisions: u32,
    graph: Option<Value>,
    stats: Option<resolve::Stats>,
}

impl Answer {
    fn failed(error: String, time: Duration) -> Self {
        Self {
            held: Err(error),
            time,
            decisions: 0,
            graph: None,
            stats: None,
        }
    }

    fn solved(graph: Value, time: Duration) -> Self {
        let held = graph["records"]
            .as_object()
            .expect("graph records")
            .keys()
            .cloned()
            .collect();
        Self {
            held: Ok(held),
            time,
            decisions: 0,
            graph: Some(graph),
            stats: None,
        }
    }

    fn signature(&self) -> Option<String> {
        self.graph.as_ref().map(|graph| {
            let bytes = serde_json::to_vec(graph).expect("graph JSON");
            subrosa::digest::B3::of(&bytes).hex().digits(64).to_owned()
        })
    }

    fn statistics(&self) -> Value {
        self.stats.map_or(Value::Null, |stats| {
            json!({
                "decisions": stats.decisions, "backtracks": stats.backtracks,
                "learned": stats.learned, "peak_set_bytes": stats.peak, "requests": stats.requests,
            })
        })
    }
}

fn sr(snapshot: &Snapshot, root: &Candidate, deny: bool, msrv: bool) -> Answer {
    if let Some(reason) = &root.unsupported {
        return Answer::failed(format!("unsupported: {reason}"), Duration::ZERO);
    }
    let request = request(root, &snapshot.names, deny, msrv);
    let start = Instant::now();
    let resolution = resolve::resolve(
        &request,
        &snapshot.names,
        Files(&snapshot.sr),
        0,
        &resolve::Prefer::default(),
    );
    let time = start.elapsed();
    match resolution {
        Ok(resolution) => {
            let mut answer = match resolution.outcome {
                Ok(solution) => Answer::solved(graph::sr(&solution, &request, &snapshot.names), time),
                Err(_) => Answer::failed("conflict".to_owned(), time),
            };
            answer.decisions = resolution.stats.decisions;
            answer.stats = Some(resolution.stats);
            answer
        }
        Err(Stop::Failed(diagnostic)) => Answer::failed(format!("{} {}", diagnostic.code, diagnostic.message), time),
        Err(Stop::Interrupted) => Answer::failed("interrupted".to_owned(), time),
    }
}

/// The answer of Cargo for `root`: each package that a build uses, and each package that its lock holds.
fn cargo(snapshot: &Snapshot, gctx: &GlobalContext, root: &Candidate) -> (Answer, BTreeSet<String>) {
    let name: InternedString = snapshot.names.read().text(root.name).into();
    let summary = (snapshot.cargo.get(&name).into_iter().flatten())
        .find(|summary| summary.version().to_string() == root.version.to_string())
        .cloned();
    let Some(summary) = summary else {
        return (
            Answer::failed("invalid in Cargo".to_owned(), Duration::ZERO),
            BTreeSet::new(),
        );
    };
    let id = summary.package_id().with_source_id(other());
    let start = Instant::now();
    let resolve = resolver::resolve(
        &[(summary.override_id(id), ResolveOpts::everything())],
        &[],
        &Summaries(&snapshot.cargo),
        &VersionPreferences::default(),
        ResolveVersion::with_rust_version(None),
        gctx,
    );
    let time = start.elapsed();
    match resolve {
        Ok(resolve) => {
            let lock = (resolve.iter())
                .filter(|&package| package != id)
                .map(|package| format!("{} {}", package.name(), package.version()))
                .collect();
            (Answer::solved(graph::cargo(&resolve, id), time), lock)
        }
        Err(error) => {
            let error = error.to_string().lines().next().unwrap_or_default().to_owned();
            (Answer::failed(error, time), BTreeSet::new())
        }
    }
}

/// Whole-answer comparison. Counts extra versions beyond one per name and compares newer versions within shared
/// buckets. A bucket holds one version in an answer, so this compares like with like. The scoreboard of a difference,
/// which no answer of Cargo decides.
fn quality(sr: &BTreeSet<String>, cargo: &BTreeSet<String>) -> [(usize, usize); 2] {
    use subrosa::format::semver::{Bucket, Version};
    let buckets = |held: &BTreeSet<String>| -> BTreeMap<(String, Bucket), Version> {
        (held.iter())
            .map(|item| {
                let (name, version) = item.split_once(' ').expect("`name version`");
                let version = Version::parse(version).expect("a version");
                ((name.to_owned(), version.compat_bucket()), version)
            })
            .collect()
    };
    let duplicates = |held: &BTreeSet<String>| {
        let names: BTreeSet<&str> = held.iter().filter_map(|item| item.split(' ').next()).collect();
        held.len() - names.len()
    };
    let (mine, theirs) = (buckets(sr), buckets(cargo));
    let (mut newer, mut older) = (0, 0);
    for (bucket, version) in &mine {
        match theirs.get(bucket).map(|other| version.cmp(other)) {
            Some(std::cmp::Ordering::Greater) => newer += 1,
            Some(std::cmp::Ordering::Less) => older += 1,
            _ => {}
        }
    }
    [(duplicates(sr), duplicates(cargo)), (newer, older)]
}

/// Why a resolve has no answer of its own: it went over the bound, or its worker stopped.
fn cut(answer: &Answer) -> Option<&str> {
    (answer.held.as_ref().err())
        .filter(|error| *error == OVER || *error == STOPPED)
        .map(String::as_str)
}

/// The class of a root: how the answers of subrosa and Cargo compare.
fn class(sr: &Answer, cargo: &Answer) -> &'static str {
    let names = |held: &BTreeSet<String>| -> BTreeSet<String> {
        held.iter()
            .map(|version| version.split(' ').next().unwrap_or_default().to_owned())
            .collect()
    };
    if cut(sr).is_some() || cut(cargo).is_some() {
        return "not compared";
    }
    match (&sr.held, &cargo.held) {
        (Ok(a), Ok(b)) if a == b && sr.graph == cargo.graph => "equal",
        (Ok(a), Ok(b)) if a == b => "other features or bindings",
        (Ok(a), Ok(b)) if a.is_subset(b) && names(a) == names(b) => "fewer duplicates",
        (Ok(_), Ok(_)) => "other versions",
        (Err(a), Err(b)) if a.starts_with("unsupported") && b == "invalid in Cargo" => "both reject the root",
        (Err(_), Err(_)) => "both fail",
        (Ok(_), Err(error)) if error.starts_with("cyclic package dependency") => "a cycle",
        (Ok(_), Err(error)) if error == "invalid in Cargo" => "invalid in Cargo",
        (Ok(_), Err(_)) => "cargo fails",
        (Err(_), Ok(_)) => "subrosa fails",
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
            Some(Answer::failed(OVER.to_owned(), bound))
        } else if self.stopped.load(SeqCst) & bit != 0 {
            Some(Answer::failed(STOPPED.to_owned(), Duration::ZERO))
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
    let text = format!("{} {}", snapshot.names.read().text(name), root.version);
    let skip = options.skip_cargo.iter().any(|skip| text.contains(skip.as_str()));
    // The versions that the lock of Cargo holds and no build uses, so the report shows each one.
    let unused = RefCell::new(Vec::new());
    let modes: [(&str, &dyn Fn() -> Answer); 4] = [
        ("sr", &|| sr(snapshot, root, false, false)),
        ("cargo", &|| match skip {
            true => Answer::failed("skipped".to_owned(), Duration::ZERO),
            false => {
                let (answer, lock) = cargo(snapshot, gctx, root);
                if let Ok(used) = &answer.held {
                    *unused.borrow_mut() = lock.difference(used).cloned().collect();
                }
                answer
            }
        }),
        ("msrv", &|| sr(snapshot, root, false, true)),
        ("deny", &|| sr(snapshot, root, true, false)),
    ];
    let mut answers = Vec::new();
    let mut rules = Vec::new();
    for (mode, (name, resolve)) in modes.iter().enumerate() {
        let answer = match slot.earlier(mode, options.bound) {
            Some(answer) => answer,
            None if slot.mark(mode as u64, start) => resolve(),
            None => return None,
        };
        if let Some(reason) = cut(&answer) {
            rules.push(format!("{name} {reason}"));
        }
        answers.push(answer);
    }
    let [plain, cargo, msrv, deny] = <[Answer; 4]>::try_from(answers).expect("an answer of each mode");
    let class = if skip { "subrosa only" } else { class(&plain, &cargo) };
    for (rule, holds) in [
        ("subrosa over 1 s", plain.time > Duration::from_secs(1)),
        ("deny over 1 s", deny.time > Duration::from_secs(1)),
        ("msrv over 1 s", msrv.time > Duration::from_secs(1)),
        ("cargo locks packages that no build uses", !unused.borrow().is_empty()),
        (
            "deny conflicts",
            plain.held.is_ok() && deny.held.is_err() && cut(&deny).is_none(),
        ),
        (
            "deny changes a selection",
            plain.held.is_ok() && deny.held.is_ok() && deny.held != plain.held,
        ),
        (
            "msrv changes a selection",
            plain.held.is_ok() && cut(&msrv).is_none() && msrv.held != plain.held,
        ),
        (
            "subrosa internal error",
            [&plain, &deny, &msrv]
                .iter()
                .any(|answer| matches!(&answer.held, Err(error) if error.starts_with("SR9001"))),
        ),
    ] {
        if holds {
            rules.push(rule.to_owned());
        }
    }
    let scored = match (&plain.held, &cargo.held) {
        (Ok(a), Ok(b)) if a != b => Some(quality(a, b)),
        _ => None,
    };
    if let Some([(mine, theirs), (newer, older)]) = scored {
        for (rule, holds) in [
            ("subrosa holds fewer duplicates", mine < theirs),
            ("cargo holds fewer duplicates", theirs < mine),
            ("subrosa holds a newer version of a bucket", newer > 0),
            ("cargo holds a newer version of a bucket", older > 0),
        ] {
            if holds {
                rules.push(rule.to_owned());
            }
        }
    }
    let count = |answer: &Answer| answer.held.as_ref().map(BTreeSet::len).map_err(Clone::clone);
    let line = json!({
        "root": text,
        "class": class,
        "rules": rules,
        "sr": count(&plain),
        "sr_us": subrosa::sys::rt::micros(plain.time),
        "sr_decisions": plain.decisions,
        "sr_stats": plain.statistics(),
        "msrv": count(&msrv),
        "msrv_bound": root.rust_version.as_ref().map(ToString::to_string),
        "msrv_us": subrosa::sys::rt::micros(msrv.time),
        "msrv_stats": msrv.statistics(),
        "graphs": { "schema": 1, "sr": plain.signature(), "cargo": cargo.signature(),
                    "msrv": msrv.signature(), "deny": deny.signature() },
        "deny": count(&deny),
        "deny_stats": deny.statistics(),
        "deny_us": subrosa::sys::rt::micros(deny.time),
        "deny_decisions": deny.decisions,
        "cargo": count(&cargo),
        "cargo_us": subrosa::sys::rt::micros(cargo.time),
        "cargo_unused": unused.take(),
        "quality": scored.map(|[duplicates, newer]| json!({ "duplicates": duplicates, "newer": newer })),
        "differ": match (&plain.held, &cargo.held) {
            (Ok(a), Ok(b)) if a != b => json!({
                "sr": a.difference(b).collect::<Vec<_>>(),
                "cargo": b.difference(a).collect::<Vec<_>>(),
            }),
            _ => json!(null),
        },
    });
    slot.mark(WRITE, start).then(|| format!("{line}\n"))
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

/// Waits for the worker `pid`. Returns `None` if `block` is false and the worker runs, else whether it exited with 0.
fn wait(pid: libc::pid_t, block: bool) -> Option<bool> {
    let mut status = 0;
    // SAFETY: `pid` is a child of this process that no other wait reaps.
    let waited = unsafe { libc::waitpid(pid, &raw mut status, if block { 0 } else { libc::WNOHANG }) };
    assert!(waited >= 0, "waitpid: {}", io::Error::last_os_error());
    (waited != 0).then(|| libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0)
}

fn kill(pid: libc::pid_t) {
    // SAFETY: `pid` is a child of this process that no wait has reaped, so no other process has its number.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

/// Resolves each root in `options.threads` worker processes. Returns whether each root ran before the deadline.
fn supervise(snapshot: &Snapshot, options: &Options, report: &File, slots: &[Slot], next: &AtomicU64) -> bool {
    let start = Instant::now();
    // The worker of each slot, and the mode in which the parent ended it at the bound. The parent never waits for
    // workers it terminates. Snapshot-mapping processes can take seconds to exit, leaving other slots unchecked
    // during waits.
    let mut workers: Vec<Option<(libc::pid_t, Option<u64>)>> = vec![None; slots.len()];
    let (mut ended, mut shown) = (0, Instant::now());
    loop {
        let left = next.load(SeqCst) < snapshot.roots.len() as u64;
        for (slot, worker) in slots.iter().zip(&mut workers) {
            if worker.is_none() && (left || slot.root.load(SeqCst) != 0) {
                slot.state.store(subrosa::sys::rt::elapsed(start) << 3, SeqCst);
                *worker = Some((fork(|| work(snapshot, options, start, next, slot, report)), None));
            }
        }
        let late =
            (options.minutes).is_some_and(|minutes| start.elapsed() > Duration::from_secs(minutes.saturating_mul(60)));
        if late {
            for &(pid, _) in workers.iter().flatten() {
                kill(pid);
                wait(pid, true);
            }
        }
        if late || workers.iter().all(Option::is_none) {
            return !late;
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
            let Some(clean) = wait(pid, false) else {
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
            ended += 1;
        }
        if shown.elapsed() > Duration::from_secs(60) {
            let started = next.load(SeqCst).min(snapshot.roots.len() as u64);
            let minutes = start.elapsed().as_secs() / 60;
            println!(
                "{started} of {} roots started, {ended} resolves ended, {minutes} min",
                snapshot.roots.len()
            );
            shown = Instant::now();
        }
    }
}

pub fn run(options: &Options) -> io::Result<()> {
    if options.threads == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a campaign needs at least one worker",
        ));
    }
    layout::<Slot>(options.threads)?;
    let (mut mismatches, mut candidacy) = (Vec::new(), Vec::new());
    let start = Instant::now();
    let snapshot = load(options, &mut mismatches, &mut candidacy);
    let workers = options.threads.min(snapshot.roots.len());
    // SAFETY: `Slot` and `AtomicU64` accept zero bytes. Allocate before replacing a report.
    let (slots, next) = unsafe { (shared::<Slot>(workers)?, &shared::<AtomicU64>(1)?[0]) };
    let loaded = start.elapsed();
    println!(
        "loaded {} roots in {:.1} s; {} lines read otherwise, {} versions are a candidate of one side only",
        snapshot.roots.len(),
        loaded.as_secs_f64(),
        mismatches.len(),
        candidacy.len()
    );
    fs::create_dir_all(&options.output).expect("the output directory");
    let path = options.output.join("roots.jsonl");
    fs::write(&path, "").expect("the report");
    let report = File::options().append(true).open(&path).expect("the report");
    let finished = supervise(&snapshot, options, &report, slots, next);
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut slowest = Vec::new();
    let report = BufReader::new(File::open(&path).expect("the report reads"));
    let mut resolved = 0;
    for line in report.lines() {
        let line = line.expect("a report line reads");
        let line: Value = serde_json::from_str(&line).expect("a line of the report");
        resolved += 1;
        let names = (line["rules"].as_array().expect("the rules").iter()).chain([&line["class"]]);
        for name in names {
            *counts.entry(name.as_str().expect("a name").to_owned()).or_default() += 1;
        }
        let time = ["sr_us", "deny_us", "msrv_us"]
            .iter()
            .filter_map(|key| line[key].as_u64())
            .max()
            .expect("a time");
        slowest.push((time, line["root"].as_str().expect("a root").to_owned()));
    }
    slowest.sort_by_key(|&(time, _)| Reverse(time));
    // The PubGrub comparison (`pubgrub`) proves by this commit that both sides read one snapshot.
    let commit = std::process::Command::new("git")
        .arg("-C")
        .arg(&options.index)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unknown".to_owned(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        );
    let mut summary = format!(
        "index: {}\nindex commit: {commit}\nroots: {}, resolved: {}{}\nloaded in {:.1} s, resolved in {:.1} s\n\
         bound of a resolve: {} s\nlines that read otherwise than in Cargo: {}\nversions that are a candidate of one \
         side only: {}\n",
        options.index.display(),
        snapshot.roots.len(),
        resolved,
        if finished { "" } else { " (the deadline ended the run)" },
        loaded.as_secs_f64(),
        (start.elapsed() - loaded).as_secs_f64(),
        options.bound.as_secs(),
        mismatches.len(),
        candidacy.len()
    );
    for (name, count) in counts {
        summary.push_str(&format!("{name}: {count}\n"));
    }
    summary.push_str("slowest roots of subrosa, plain, deny, or msrv:\n");
    for (time, root) in slowest.iter().take(20) {
        summary.push_str(&format!("  {:.3} s {root}\n", *time as f64 / 1e6));
    }
    for mismatch in mismatches.iter().take(50) {
        summary.push_str(&format!("mismatch: {mismatch}\n"));
    }
    for line in candidacy.iter().take(50) {
        summary.push_str(&format!("candidate of one side: {line}\n"));
    }
    fs::write(options.output.join("summary.txt"), &summary).expect("the summary writes");
    print!("{summary}");
    Ok(())
}

/// JSON-line answers in `output` for `roots` entries (`name version`). Gives subrosa versions, Cargo lock versions, and
/// Cargo build versions. Triage checks Cargo lock and build sets against pinned `cargo metadata` and `cargo tree`.
/// The campaign therefore validates its Cargo model independently.
pub fn sets(options: &Options, roots: &Path) {
    let snapshot = load(options, &mut Vec::new(), &mut Vec::new());
    let gctx = GlobalContext::default().expect("a global context");
    let mut out = Vec::new();
    for line in fs::read_to_string(roots).expect("the roots read").lines() {
        let (name, version) = line.split_once(' ').expect("`name version`");
        let found = (snapshot.names.read().get(name.as_bytes()))
            .and_then(|name| snapshot.sr.get(&name))
            .and_then(|versions| {
                versions
                    .candidates()
                    .iter()
                    .find(|candidate| candidate.version.to_string() == version)
            });
        let answer = match found {
            Some(root) => {
                let (plain, (cargo, lock)) = (sr(&snapshot, root, false, false), cargo(&snapshot, &gctx, root));
                json!({ "root": line, "sr": plain.held, "lock": lock, "used": cargo.held,
                        "sr_graph": plain.graph, "cargo_graph": cargo.graph })
            }
            None => json!({ "root": line, "missing": true }),
        };
        serde_json::to_writer(&mut out, &answer).expect("a JSON value writes into a vector");
        out.push(b'\n');
    }
    fs::write(&options.output, out).expect("the sets write");
}

/// The PubGrub comparison. Joins the roots of the campaign in `output` with the CSV that
/// `pubgrub-crates-benchmark --mode pub --with-solana` writes for the same index commit, by `name version`. Writes
/// `<output>/pubgrub.txt`: the roots of each side, each root that one side resolves and the other does not, and the
/// solve times of subrosa (plain), PubGrub, and Cargo over the roots of both. Each side times one solve on one thread,
/// so run both on one host with one thread count.
pub fn pubgrub(output: &Path, csv: &Path) {
    let summary = fs::read_to_string(output.join("summary.txt")).expect("the summary of the campaign reads");
    let commit = (summary.lines())
        .find_map(|line| line.strip_prefix("index commit: "))
        .expect("the summary names its index commit");
    // The benchmark names its output `out_..._index_hash_<the first 4 hex digits of the commit>.csv`.
    let file = csv.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let hash = file
        .rsplit_once("_index_hash_")
        .map(|(_, hash)| hash.trim_end_matches(".csv"));
    assert!(
        hash.is_some_and(|hash| hash.len() == 4 && commit.starts_with(hash)),
        "{file} comes from another index commit than {commit}"
    );
    let text = fs::read_to_string(csv).expect("the CSV reads");
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().expect("a header line").split(',').collect();
    let column = |name: &str| {
        header
            .iter()
            .position(|field| *field == name)
            .expect("the columns of the benchmark")
    };
    let (name, version, time, succeeded) = (column("name"), column("ver"), column("time"), column("succeeded"));
    // No crate name and no version holds a comma, so a row splits at each comma.
    let mut row = Vec::with_capacity(header.len());
    let theirs: FastMap<String, (u64, bool)> = lines
        .map(|line| {
            row.clear();
            row.extend(line.split(','));
            let seconds: f64 = row[time].parse().expect("a time in seconds");
            let micros = (seconds * 1e6) as u64;
            (
                format!("{} {}", row[name], row[version]),
                (micros, row[succeeded] == "true"),
            )
        })
        .collect();
    let report = BufReader::new(File::open(output.join("roots.jsonl")).expect("the roots of the campaign read"));
    let (mut ours, mut times, mut only) = (0, Vec::new(), [Vec::new(), Vec::new()]);
    for line in report.lines() {
        let line: Value = serde_json::from_str(&line.expect("a line reads")).expect("a line of the report");
        ours += 1;
        let root = line["root"].as_str().expect("a root");
        let Some(&(pubgrub_us, pubgrub_ok)) = theirs.get(root) else {
            continue;
        };
        let sr_ok = line["sr"].get("Ok").is_some();
        if sr_ok != pubgrub_ok {
            only[usize::from(pubgrub_ok)].push(root.to_owned());
        }
        let micros = |key: &str| line[key].as_u64().expect("a time");
        times.push((micros("sr_us"), pubgrub_us, micros("cargo_us")));
    }
    assert!(!times.is_empty(), "no root of {file} is a root of the campaign");
    let total = |pick: fn(&(u64, u64, u64)) -> u64| times.iter().map(pick).sum::<u64>() as f64 / 1e6;
    let mut ratios: Vec<f64> = (times.iter())
        .filter(|&&(sr, pubgrub, _)| sr > 0 && pubgrub > 0)
        .map(|&(sr, pubgrub, _)| pubgrub as f64 / sr as f64)
        .collect();
    ratios.sort_by(f64::total_cmp);
    let geometric = (ratios.iter().map(|ratio| ratio.ln()).sum::<f64>() / ratios.len() as f64).exp();
    let mut out = format!(
        "index commit: {commit}\nroots: campaign {ours}, pubgrub {}, both {}\nresolves on one side only: subrosa {}, \
         pubgrub {}\nsolve time over the roots of both: subrosa {:.1} s, pubgrub {:.1} s, cargo {:.1} s\nratio pubgrub / \
         subrosa of each root: median {:.3}, geometric mean {geometric:.3}, of {} roots\n",
        theirs.len(),
        times.len(),
        only[0].len(),
        only[1].len(),
        total(|&(sr, _, _)| sr),
        total(|&(_, pubgrub, _)| pubgrub),
        total(|&(_, _, cargo)| cargo),
        ratios.get(ratios.len() / 2).copied().unwrap_or(f64::NAN),
        ratios.len(),
    );
    for (side, roots) in ["subrosa", "pubgrub"].iter().zip(&only) {
        for root in roots.iter().take(50) {
            out.push_str(&format!("only {side} resolves: {root}\n"));
        }
    }
    fs::write(output.join("pubgrub.txt"), &out).expect("the comparison writes");
    print!("{out}");
}
