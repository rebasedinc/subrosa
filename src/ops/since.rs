//! `--since`: the units of a plan that the changes since a base commit can affect. The recorded build of
//! the same request names the inputs of each unit. A change to an input of the plan, or no comparison, keeps each
//! unit. The dependents of each selected unit are selected too. The plan keeps each selected root with its input
//! closure, in the contexts of the whole plan.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        Engine, Query, Read, Value,
        inputs::{Digest, DirEntries, Drift, FileDigest, NativeMetadata, PathKind, Queried, RealPath, Rights},
    },
    exec,
    format::native,
    model::{
        Id, Interner,
        hash::{FastMap, FastSet},
    },
    plan::{self, Lowered, Plan, Unit, Units},
    project::{self, CrateKind, Load, Root},
    resolve, source,
    store::{self, Look, Observed, Store},
    sys::{
        fs::{normal, real, slashed_bytes},
        rt,
    },
    toolchain::Found,
    toolchain::Mode,
    vcs::{self, Base, Comparison, Unavailable},
    view,
};

/// Why a selection keeps each unit of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Widened {
    /// No comparison is available.
    Unavailable(Unavailable),
    /// A change touches an input of the plan, at this path below the root.
    Plan(String),
    /// The state holds no recorded build of the request.
    Unrecorded,
    /// A variable that the recorded build read changed.
    Variable,
    /// The case records lack evidence that the observer covered all runtime inputs.
    Runtime,
    /// The plan of the base commit is not available: why.
    Base(String),
}

impl Widened {
    /// The stable name of the reason in a record.
    #[must_use]
    pub const fn reason(&self) -> &'static str {
        match self {
            Self::Unavailable(unavailable) => unavailable.reason(),
            Self::Plan(_) => "plan-input",
            Self::Unrecorded => "no-recorded-build",
            Self::Variable => "variable",
            Self::Runtime => "runtime",
            Self::Base(_) => "base-unplanned",
        }
    }

    /// The reason as a sentence.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Unavailable(unavailable) => unavailable.message(),
            Self::Plan(path) => format!("the plan reads `{path}`, which changed"),
            Self::Unrecorded => "the state holds no recorded build of this request".to_owned(),
            Self::Variable => "a variable that the recorded build read changed".to_owned(),
            Self::Runtime => "each case needs verified coverage of its runtime inputs".to_owned(),
            Self::Base(why) => format!("the plan of the base commit is not available: {why}"),
        }
    }
}

/// The decision for one unit of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A recorded input changed between the base and the worktree, at this path below the root.
    Changed(String),
    /// A recorded input changed after the recorded build, at this path.
    Stale(String),
    /// The recorded build holds no complete observation of the unit.
    Unrecorded,
    /// It reads the git directory, at this path.
    Repository(String),
    /// The plan of the base has no unit in its context: a new unit, or a changed context. It holds the changed path
    /// that the plan reads.
    Context(String),
    /// An input of the plan moved after the recorded build, and the recorded run had another invocation, or it read a
    /// Cargo answer.
    Invoked,
    /// It needs the selected unit with this ID.
    Dependency(B3),
    /// A selected unit needs it, and no recorded input of it changed.
    Needed,
    /// The selection keeps each unit.
    Widened,
    /// No recorded input of it changed, and no selected unit needs it.
    Unchanged,
    /// The plan of the base has it, and the plan of now has not. It holds the changed path that the plan reads.
    Removed(String),
}

impl Reason {
    /// The stable name of the reason in a record.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Changed(_) => "changed",
            Self::Stale(_) => "stale",
            Self::Unrecorded => "unrecorded",
            Self::Repository(_) => "repository",
            Self::Context(_) => "context",
            Self::Invoked => "invocation",
            Self::Dependency(_) => "dependency",
            Self::Needed => "needed",
            Self::Widened => "widened",
            Self::Unchanged => "unchanged",
            Self::Removed(_) => "removed",
        }
    }

    /// The path or the unit ID that caused the decision.
    #[must_use]
    pub fn cause(&self) -> Option<String> {
        match self {
            Self::Changed(path)
            | Self::Stale(path)
            | Self::Repository(path)
            | Self::Context(path)
            | Self::Removed(path) => Some(path.clone()),
            Self::Dependency(unit) => Some(unit.to_string()),
            Self::Unrecorded | Self::Invoked | Self::Needed | Self::Widened | Self::Unchanged => None,
        }
    }
}

/// A comparison of `--since`, or why none is available, with the git processes that it started and the bytes that they
/// gave.
pub(crate) type Compared = (Result<Comparison, Unavailable>, vcs::Tally);

/// The work whose inputs the comparison must cover.
#[derive(Clone, Copy)]
pub(crate) enum Work {
    /// Compare the recorded inputs of build actions.
    Build,
    /// Prepare test binaries. A worktree change can affect the tests they contain.
    TestBinaries,
    /// Execute test cases. Runtime inputs can change outside Git.
    Cases,
}

/// What `--since` selected.
#[derive(Clone, Debug)]
pub struct Selection {
    /// The base as the request spells it.
    pub since: String,
    /// The comparison of the worktree with the base.
    pub comparison: Result<Comparison, Unavailable>,
    /// Why the selection keeps each unit, when it does.
    pub widened: Option<Widened>,
    /// Each unit of the whole plan, in plan order, with its decision.
    pub units: Vec<Choice>,
    /// Each unit of the plan of the base that the whole plan lacks, in the order of the plan of the base. Its reason is
    /// [`Reason::Removed`].
    pub removed: Vec<Choice>,
    /// The git processes that the comparison and the evaluation of the base started.
    pub processes: u32,
    /// The bytes that they read from git.
    pub read: u64,
}

/// One unit of the whole plan and its decision.
#[derive(Clone, Debug)]
pub struct Choice {
    /// The unit ID.
    pub id: B3,
    /// The package name.
    pub package: String,
    /// The crate name.
    pub krate: String,
    /// What it builds.
    pub kind: CrateKind,
    /// Whether rustc builds it as a test harness.
    pub harness: bool,
    /// Whether the selected plan holds it.
    pub selected: bool,
    /// The reason for the decision.
    pub reason: Reason,
}

impl Choice {
    /// The decision `reason` for `unit`, whose names are in `names`. The selected plan holds the unit when `selected`.
    fn new(unit: &Unit, names: &Interner, selected: bool, reason: Reason) -> Self {
        Self {
            id: unit.id,
            package: names.text(unit.package).to_owned(),
            krate: names.text(unit.krate).to_owned(),
            kind: unit.kind,
            harness: unit.harness,
            selected,
            reason,
        }
    }
}

/// The selection of `--since <since>` for the plan of `request` in `mode` of the project at `root`, and the request of
/// its plan. Each context of one request shares its comparison with the base that `since` names.
///
/// # Errors
///
/// The errors of the plan, and those of an input that the plan reads.
pub(crate) async fn select(
    engine: &mut Engine,
    runtime: &rt::Context,
    root: &Root,
    (request, mode, store): (&plan::Request, Mode, &Path),
    (since, cached, work): (&str, &mut Option<Compared>, Work),
) -> Result<(Selection, plan::Request), Vec<Diagnostic>> {
    let (comparison, counted): &Compared = match cached {
        Some(comparison) => comparison,
        None => cached.insert(compared(runtime, &root.dir, store, since).await),
    };
    // Each input that the recorded build read, verified now. The plan of now can give a record that the build shares
    // with it other dependencies, so these reads come first.
    let built = (root.clone(), request.clone(), (mode, store.to_path_buf()));
    let runtime_inputs = match work {
        Work::Build => false,
        Work::TestBinaries => comparison.as_ref().is_ok_and(|git| !git.changes.is_empty()),
        Work::Cases => true,
    };
    let recorded = if comparison.is_ok() && !runtime_inputs {
        engine.inputs::<exec::Built>(runtime, &built).await
    } else {
        None
    };
    let units = engine.get::<Plan>(runtime, &Plan::key(root, request, mode)).await?;
    let mut based = (0, 0);
    let decided = match comparison {
        Ok(_) if runtime_inputs => Err(Widened::Runtime),
        Ok(comparison) => {
            let known = (comparison, &*units, recorded.unwrap_or_default());
            decide(engine, runtime, root, (request, mode, store), known, &mut based).await?
        }
        Err(unavailable) => Err(Widened::Unavailable(unavailable.clone())),
    };
    let (widened, mut reasons, removed) = match decided {
        Ok((reasons, removed)) => (None, reasons, removed),
        Err(widened) => (
            Some(widened),
            vec![Some(Reason::Widened); units.units.len()],
            Vec::new(),
        ),
    };
    let seeds = Id::range(units.units.len()).filter(|unit| reasons[unit.index()].is_some());
    let affected = units.dependents().reachable(seeds);
    for unit in &affected {
        if reasons[unit.index()].is_none() {
            let mut inputs = units.units[unit.index()].inputs.iter().map(plan::Input::unit);
            let cause = inputs.find(|input| affected.contains(*input));
            reasons[unit.index()] = cause.map(|cause| Reason::Dependency(units.units[cause.index()].id));
        }
    }
    let roots: Vec<Id<Unit>> = (units.roots.iter().copied())
        .filter(|root| affected.contains(*root))
        .collect();
    let needed = units.needed(roots.iter().copied());
    let names = engine.names().read();
    let choices = (Id::range(units.units.len()).zip(reasons))
        .map(|(at, reason)| {
            let selected = needed.contains(at);
            let reason = match (reason, selected) {
                (Some(reason), _) => reason,
                (None, true) => Reason::Needed,
                (None, false) => Reason::Unchanged,
            };
            Choice::new(&units.units[at.index()], &names, selected, reason)
        })
        .collect();
    drop(names);
    let kept = (roots.len() < units.roots.len())
        .then(|| plan::Kept::new((roots.iter()).map(|root| units.units[root.index()].id).collect()));
    let selection = Selection {
        since: since.to_owned(),
        comparison: comparison.clone(),
        widened,
        units: choices,
        removed,
        processes: counted.processes + based.0,
        read: counted.read + based.1,
    };
    Ok((
        selection,
        plan::Request {
            selected: kept,
            ..request.clone()
        },
    ))
}

/// The comparison of the worktree that holds `dir` with the base that `since` names, through the git of the machine.
/// The git of a store keeps its notes in `store`.
pub(crate) async fn compared(runtime: &rt::Context, dir: &Path, store: &Path, since: &str) -> Compared {
    let mut tally = vcs::Tally::default();
    let git = vcs::Git::find(runtime, store, std::env::vars_os().collect()).await;
    let compared = match git {
        Ok(git) => vcs::compare(runtime, (&git, &mut tally), (dir, store), &Base::parse(since)).await,
        Err(error) => Err(Unavailable::Repository(error.message.to_string())),
    };
    (compared, tally)
}

/// The reason of each unit of `units` that a change of `comparison` can affect directly, or why each unit is selected.
/// It reads the inputs of the plan, and the recorded build of the request with what each of its actions observed.
/// `reads` holds each input that the recorded build read, verified now.
/// `tally` takes the git processes and bytes of the tree of the base and of a second comparison.
///
/// # Errors
///
/// The errors of the real path of the root, and SR5032 when the worktree changed after the comparison read it.
async fn decide(
    engine: &mut Engine,
    runtime: &rt::Context,
    root: &Root,
    (request, mode, store): (&plan::Request, Mode, &Path),
    (comparison, units, reads): (&Comparison, &Units, Vec<Read>),
    tally: &mut (u32, u64),
) -> Result<Result<(Vec<Option<Reason>>, Vec<Choice>), Widened>, Vec<Diagnostic>> {
    let changed = Changed::new(comparison);
    let mut planned: Vec<Read> = Vec::new();
    let whole = Plan::key(root, request, mode);
    planned.extend(engine.inputs::<Plan>(runtime, &whole).await.unwrap_or_default());
    let lowered = (root.clone(), request.clone(), mode);
    planned.extend(engine.inputs::<Lowered>(runtime, &lowered).await.unwrap_or_default());
    planned.extend(engine.inputs::<view::Facts>(runtime, root).await.unwrap_or_default());
    // The answers to workspace queries and the served manifests read declarations without the toolchain.
    let declarations = (root.clone(), false);
    planned.extend(
        engine
            .inputs::<view::CargoWorkspace>(runtime, &declarations)
            .await
            .unwrap_or_default(),
    );
    // `Lowered` reads the lint decision of each member through `project::CanRecordUnused`.
    // Each unit that compiles the file observes it. Its contents do not change the plan.
    let roots: FastSet<PathBuf> = {
        let names = engine.names().read();
        (units.units.iter())
            .filter_map(|unit| Some(unit.member_root(&root.dir, &names)?.0))
            .collect()
    };
    planned
        .retain(|read| read.query != FileDigest::NAME || read.path.as_ref().is_none_or(|path| !roots.contains(path)));
    let real = engine.get::<RealPath>(runtime, &root.dir.join(crate::MANIFEST)).await?;
    let real = project::real_of(root, (*real).as_deref());
    // The plan names each path below the root as the root spells it. On Windows, that spelling keeps an 8.3 name or a
    // junction of the working directory. The comparison names real paths.
    let to_real = project::Rebase {
        from: &root.dir,
        to: &real,
    };
    // The first change that the plan reads. The plan of the base then decides each unit that it can affect.
    let replanned = planned.iter().find_map(|read| {
        let bytes = folded_path(&to_real.path(read.path.as_deref()?));
        let rel = changed.relative(&bytes)?;
        match read.query {
            query if query == DirEntries::NAME => changed.listing(rel),
            _ => changed.file(rel),
        }
        .map(|path| String::from_utf8_lossy(path).into_owned())
    });
    let built = (root.clone(), request.clone(), (mode, store.to_path_buf()));
    let Some(outcome) = engine.saved::<exec::Built>(runtime, &built).await else {
        return Ok(Err(Widened::Unrecorded));
    };
    // An input of the plan that moved after the recorded build can change the invocation of each unit.
    let (mut stale, mut moved) = (Vec::new(), false);
    for read in reads
        .into_iter()
        .filter(|read| read.changed && read.query != Drift::NAME)
    {
        match read.path {
            None => return Ok(Err(Widened::Variable)),
            Some(path) => {
                moved |= planned
                    .iter()
                    .any(|input| input.query == read.query && input.path.as_ref() == Some(&path));
                stale.push((path, read.query));
            }
        }
    }
    stale.sort();
    let found: FastMap<B3, Arc<Found>> = (outcome.done())
        .filter(|done| done.run)
        .filter_map(|done| Some((done.unit, done.found.clone()?)))
        .collect();
    let now = match moved || replanned.is_some() {
        true => {
            let lowering = engine.get::<Lowered>(runtime, &lowered).await?;
            Some(invocations(engine, units, &lowering, &found))
        }
        false => None,
    };
    let based = match &replanned {
        Some(path) => {
            let known = (comparison, &mut *tally, &found);
            match based(engine, runtime, (root, &real), (request, mode, store), known).await {
                Ok((based, then)) => Some((path.clone(), based, then)),
                Err(widened) => return Ok(Err(widened.unwrap_or_else(|| Widened::Plan(path.clone())))),
            }
        }
        None => None,
    };
    // A unit that read a Cargo answer reads the inputs of the plan.
    let answers = match (&replanned, moved) {
        (Some(path), _) => Some(Reason::Changed(path.clone())),
        (None, true) => Some(Reason::Invoked),
        (None, false) => None,
    };
    // A read after a change since the start of the revision can see a later worktree than the comparison did.
    // Where the comparison saw no change, subrosa compares again with the same base. A change there now is SR5032,
    // because the selection could mix two states of the worktree.
    let unseen: Vec<(Vec<u8>, PathBuf)> = (engine.late())
        .filter_map(|path| {
            let bytes = folded_path(&to_real.path(&path));
            let rel = changed.relative(&bytes)?;
            (changed.sees(rel) != [true; 2]).then(|| (rel.to_vec(), normal(&path)))
        })
        .collect();
    if !unseen.is_empty() {
        let (again, counted) = compared(runtime, &root.dir, store, &comparison.base.hex()).await;
        tally.0 += counted.processes;
        tally.1 += counted.read;
        let again = match again {
            Ok(again) => again,
            Err(unavailable) => return Ok(Err(Widened::Unavailable(unavailable))),
        };
        let seen = Changed::new(&again);
        let new = |rel: &[u8]| (seen.sees(rel).into_iter().zip(changed.sees(rel))).any(|(now, then)| now && !then);
        if let Some((_, path)) = unseen.iter().find(|(rel, _)| new(rel)) {
            return Err(vec![super::query::stale(path, Some(&root.dir))]);
        }
    }
    let (held, workspace) = (Store::new(store.to_path_buf()), store::workspace(&root.dir));
    // Each record is a file, and a link can lead each observed path elsewhere, so the reasons come from a worker.
    let observed = runtime
        .blocking(0, move || {
            (outcome.done().zip(exec::observed(&held, &outcome, &workspace)))
                .map(|(done, (unit, observed))| {
                    let reason = match observed {
                        None => Some(Reason::Unrecorded),
                        Some(observed) => changed.reason(&observed, (&real, answers.as_ref()), &stale),
                    };
                    let invoked = moved.then(|| {
                        let (mut lines, _) = held.invocation(&done.invocation)?;
                        if done.run {
                            exec::plan_lines(&mut lines);
                        }
                        Some(lines)
                    });
                    ((unit, done.run), reason, invoked)
                })
                .collect::<Vec<_>>()
        })
        .await;
    let index: FastMap<B3, usize> = (units.units.iter().enumerate())
        .map(|(at, unit)| (unit.id, at))
        .collect();
    let mut reasons = vec![None; units.units.len()];
    let (mut recorded, mut other) = (vec![false; units.units.len()], Vec::new());
    for (key, reason, invoked) in observed {
        let Some(&at) = index.get(&key.0) else {
            continue;
        };
        recorded[at] = true;
        reasons[at] = reasons[at].take().or(reason);
        // The recorded run observed the inputs of another invocation.
        if invoked.is_some_and(|lines| lines.as_ref() != now.as_ref().and_then(|now| now.get(&key))) {
            other.push(at);
        }
    }
    // A unit whose action has no equal invocation at the base is new, or has another context. A unit of the base that
    // the plan of now lacks is removed.
    let mut removed = Vec::new();
    if let (Some((path, based, then)), Some(now)) = (based, now) {
        let names = engine.names().read();
        removed = (then.units.iter())
            .filter(|unit| !index.contains_key(&unit.id))
            .map(|unit| Choice::new(unit, &names, false, Reason::Removed(path.clone())))
            .collect();
        for (key, lines) in now {
            if based.get(&key) != Some(&lines)
                && let Some(reason) = index.get(&key.0).map(|&at| &mut reasons[at])
                && reason.is_none()
            {
                *reason = Some(Reason::Context(path.clone()));
            }
        }
    }
    for (reason, recorded) in reasons.iter_mut().zip(recorded) {
        if !recorded {
            reason.get_or_insert(Reason::Unrecorded);
        }
    }
    for at in other {
        reasons[at].get_or_insert(Reason::Invoked);
    }
    Ok(Ok((reasons, removed)))
}

/// The invocation of each action of the plan of `request` in `mode` at the base commit of `comparison`, as text, by the
/// ID of its unit and whether it runs a build script, and the units of that plan. `tally` takes the git processes
/// and bytes of the tree of the base. The tree of the base comes from the
/// repository into the store, and the same engine plans it as a root of its own. The plan resolves no lock and acquires
/// no source. `None` when the base has other settings, which no invocation holds. Another widening when the base does
/// not plan.
async fn based(
    engine: &mut Engine,
    runtime: &rt::Context,
    (root, real): (&Root, &Path),
    (request, mode, store): (&plan::Request, Mode, &Path),
    (comparison, tally, found): (&Comparison, &mut (u32, u64), &FastMap<B3, Arc<Found>>),
) -> Result<(Invocations, Value<Units>), Option<Widened>> {
    let unplanned = |message: String| Some(Widened::Base(message));
    let git = vcs::Git::find(runtime, store, std::env::vars_os().collect()).await;
    let git = git.map_err(|error| unplanned(error.message.to_string()))?;
    let held = Store::new(store.to_path_buf());
    let tree = source::base_tree(
        runtime,
        &git,
        &held,
        (&comparison.root, &comparison.git),
        comparison.base,
    )
    .await;
    let tree = tree.map_err(|error| unplanned(error.message.to_string()))?;
    // A tree that streamed took one `ls-tree` and one `cat-file`.
    if let Some(read) = tree.read {
        tally.0 += 2;
        tally.1 += read;
    }
    let outside = || unplanned("the project is outside the repository".to_owned());
    let start = held
        .path(&tree.dir)
        .join(real.strip_prefix(&comparison.root).map_err(|_| outside())?);
    let origins = engine.reclaim::<source::Origins>();
    let resolves = engine.reclaim::<resolve::Report>();
    engine.lend(resolve::Report {
        locked: Some("--locked"),
        now: resolves.as_ref().map_or_else(resolve::instant, |resolves| resolves.now),
        jobs: resolves.as_ref().and_then(|resolves| resolves.jobs),
        update: None,
        resolved: Vec::new(),
    });
    let planned = async {
        let base = (*project::find(runtime, engine, &start).await?).clone();
        let units = engine.get::<Plan>(runtime, &Plan::key(&base, request, mode)).await?;
        let lowering = engine
            .get::<Lowered>(runtime, &(base.clone(), request.clone(), mode))
            .await?;
        let settled =
            engine.get::<Load>(runtime, &base).await?.settings == engine.get::<Load>(runtime, root).await?.settings;
        Ok::<_, Vec<Diagnostic>>(settled.then(|| (invocations(engine, &units, &lowering, found), units)))
    }
    .await;
    drop(engine.reclaim::<resolve::Report>());
    if let Some(resolves) = resolves {
        engine.lend(resolves);
    }
    if let Some(origins) = origins {
        engine.lend(origins);
    }
    match planned {
        Ok(Some(based)) => Ok(based),
        Ok(None) => Err(None),
        Err(errors) => Err(unplanned(
            errors
                .first()
                .map_or_else(String::new, |error| error.message.to_string()),
        )),
    }
}

/// The invocation of each action as text, by the ID of its unit and whether it runs a build script.
type Invocations = FastMap<(B3, bool), Vec<String>>;

/// The invocations of `lowering` of `units`. `found` holds what the recorded run of each build script discovered, by
/// the ID of its unit.
fn invocations(
    engine: &Engine,
    units: &Units,
    lowering: &crate::toolchain::Lowering,
    found: &FastMap<B3, Arc<Found>>,
) -> Invocations {
    let names = engine.names().read();
    let discovered = |run: u32| found.get(&units.units[lowering.unit(run as usize).0].id).cloned();
    (0..lowering.len())
        .map(|index| {
            let (unit, run) = lowering.unit(index);
            let lines = exec::lines((lowering, units, &names), index, false, &discovered);
            ((units.units[unit].id, run), lines)
        })
        .collect()
}

/// The path that a lookup of `path` reaches now: its longest existing ancestor with each link resolved, then the rest.
fn resolved(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let (Ok(found), Ok(rest)) = (real(ancestor), path.strip_prefix(ancestor)) {
            return normal(&found.join(rest));
        }
    }
    normal(path)
}

/// Each path that a lookup of `path` passes now: `path`, the path after each link in it, and the path that it reaches.
/// A link can lead a read of a path below the root elsewhere, or a read of another path below the root.
fn passed(path: &Path) -> Vec<PathBuf> {
    let (mut at, reached, mut passed) = (normal(path), resolved(path), Vec::new());
    // No host follows more links than 40.
    while at != reached && passed.len() < 40 {
        let led = |link: &Path| {
            let to = link.with_file_name(std::fs::read_link(link).ok()?);
            Some(normal(&to.join(at.strip_prefix(link).ok()?)))
        };
        let Some(next) = at.ancestors().filter_map(led).last() else {
            break;
        };
        passed.push(std::mem::replace(&mut at, next));
    }
    passed.extend([at, reached]);
    passed.dedup();
    passed
}

/// The path for a comparison, in ASCII lower case with a final separator.
fn folded_path(path: &Path) -> Vec<u8> {
    let path = slashed_bytes(path);
    let mut bytes = Vec::with_capacity(path.len() + 1);
    bytes.extend(path.iter().map(u8::to_ascii_lowercase));
    bytes.push(b'/');
    bytes
}

/// The paths of a comparison, for lookups. Each one is folded to ASCII lower case, because a host can ignore case, and
/// a match of two paths that differ only in case selects more work, never less.
struct Changed {
    /// The root, with `/` and a final `/`.
    root: Vec<u8>,
    /// The git directory, with `/` and a final `/`.
    git: Vec<u8>,
    /// Each changed path below the root, sorted, with its original Git spelling.
    paths: Vec<(Vec<u8>, Vec<u8>)>,
    /// Each directory whose entries changed, sorted.
    listings: Vec<Vec<u8>>,
}

impl Changed {
    fn new(comparison: &Comparison) -> Self {
        let mut paths: Vec<_> = (comparison.changes.iter())
            .map(|change| (change.path.to_ascii_lowercase(), change.path.clone()))
            .collect();
        paths.sort();
        let mut listings: Vec<Vec<u8>> = (comparison.listings.iter())
            .map(|dir| dir.to_ascii_lowercase())
            .collect();
        listings.sort();
        Self {
            root: folded_path(&comparison.root),
            git: folded_path(&comparison.git),
            paths,
            listings,
        }
    }

    /// The path below the root, with its final separator. The root gives an empty slice.
    fn relative<'a>(&self, bytes: &'a [u8]) -> Option<&'a [u8]> {
        bytes.strip_prefix(self.root.as_slice())
    }

    /// Why a run that observed the path `path` as `look`, and named it `name`, is selected by a change: it reads the git
    /// directory, or a change matches the path.
    fn observation(&self, path: &Path, name: &OsStr, look: Look) -> Option<Reason> {
        let folded = folded_path(path);
        let rel = self.relative(&folded);
        let dot = rel.is_some_and(|rel| rel.split(|&byte| byte == b'/').next() == Some(b".git"));
        if dot || folded.starts_with(&self.git) {
            return Some(Reason::Repository(path.display().to_string()));
        }
        let changed = match (look, rel) {
            // A directory query sees the entries of its directory.
            (Look::Metadata(crate::format::trace::Call::Listing), Some(rel)) => self.listing(
                rel.iter()
                    .rposition(|&byte| byte == b'/')
                    .map_or(&rel[..0], |at| &rel[..at]),
            ),
            // A change below a directory can change its kind only if an entry appears or disappears. The same holds
            // for the fields that the metadata of a directory keys: its identity, its mode, and its owner.
            // The worktree root exists at both endpoints. A replaced link at or above the path still matters.
            (Look::Kind | Look::Metadata(_), Some(rel)) if rel.is_empty() || self.listings.is_empty() => {
                self.above(rel)
            }
            (Look::Content | Look::Loader | Look::Kind | Look::Rights | Look::Metadata(_) | Look::Tree, Some(rel)) => {
                self.file(rel)
            }
            (Look::Entries, Some(rel)) => self.listing(rel),
            (Look::Search, _) => self.program(name),
            _ => None,
        };
        changed.map(|path| Reason::Changed(String::from_utf8_lossy(path).into_owned()))
    }

    /// The change that a read of the file, the tree, or the kind of the entry at `rel` sees: at `rel`, at a directory
    /// above it, or below it. An entry that appears or disappears has a change at it or below it.
    fn file(&self, rel: &[u8]) -> Option<&[u8]> {
        self.above(rel).or_else(|| {
            let at = self.paths.partition_point(|(path, _)| path.as_slice() < rel);
            let (path, shown) = self.paths.get(at)?;
            path.starts_with(rel).then_some(shown)
        })
    }

    /// Whether a read of the file at `rel`, and a listing of the directory at `rel`, see a change.
    fn sees(&self, rel: &[u8]) -> [bool; 2] {
        [self.file(rel).is_some(), self.listing(rel).is_some()]
    }

    /// The change that a listing of the directory at `rel` sees: a change of its entries, or a change at a directory
    /// above it.
    fn listing(&self, rel: &[u8]) -> Option<&[u8]> {
        let name = rel.strip_suffix(b"/").unwrap_or(rel);
        match self.listings.binary_search_by(|dir| dir.as_slice().cmp(name)) {
            Ok(at) => Some(&self.listings[at]),
            Err(_) => self.above(rel),
        }
    }

    /// The change at `rel` or at a directory above it: a replaced directory, a submodule, or an untracked repository.
    fn above(&self, rel: &[u8]) -> Option<&[u8]> {
        let mut end = rel.len();
        while let Some(slash) = rel[..end].iter().rposition(|&byte| byte == b'/') {
            end = slash;
            let at = self
                .paths
                .binary_search_by(|(path, _)| path.as_slice().cmp(&rel[..end]));
            if let Ok(at) = at {
                return Some(&self.paths[at].1);
            }
        }
        None
    }

    /// The change whose name is the program `name`, which a search of `PATH` can find.
    fn program(&self, name: &OsStr) -> Option<&[u8]> {
        let name = native::bytes(name).to_ascii_lowercase();
        (self.paths.iter())
            .find(|(path, _)| path.rsplit(|&byte| byte == b'/').next() == Some(name.as_slice()))
            .map(|(_, shown)| shown.as_slice())
    }

    /// Why the run of a unit that observed `observed`, below the root `real`, is selected. `stale` holds each sorted path
    /// with the input query that changed after the recorded build. `answers` gives the reason for a Cargo answer. Each
    /// observed path matches as the run named it, and at each path that a lookup of it passes now. It reads the filesystem.
    fn reason(
        &self,
        observed: &Observed,
        (real, answers): (&Path, Option<&Reason>),
        stale: &[(PathBuf, &'static str)],
    ) -> Option<Reason> {
        for (name, look, _) in &observed.paths {
            let path = real.join(name);
            if let Some(reason) = (passed(&path).iter()).find_map(|at| self.observation(at, name, *look)) {
                return Some(reason);
            }
            let exact = |path: &Path, query| {
                let at = stale
                    .binary_search_by(|(old, found)| (old.as_path(), *found).cmp(&(path, query)))
                    .ok()?;
                Some(&stale[at].0)
            };
            let moved = match look {
                Look::Content | Look::Loader => exact(path.as_path(), Digest::NAME),
                Look::Kind => exact(path.as_path(), PathKind::NAME),
                Look::Rights => exact(path.as_path(), Rights::NAME),
                // A directory query watches its directory.
                Look::Metadata(crate::format::trace::Call::Listing) => {
                    path.parent().and_then(|dir| exact(dir, Queried::NAME))
                }
                Look::Metadata(_) => exact(path.as_path(), NativeMetadata::NAME),
                Look::Entries => exact(path.as_path(), DirEntries::NAME),
                Look::Tree => {
                    let start = stale.partition_point(|(old, _)| *old < path);
                    stale
                        .get(start)
                        .map(|(old, _)| old)
                        .filter(|old| old.starts_with(&path))
                }
                Look::Search => stale
                    .iter()
                    .map(|(old, _)| old)
                    .find(|old| old.file_name() == Some(name.as_os_str())),
                Look::Answer | Look::Served | Look::Sdk => None,
            };
            if let (Look::Answer | Look::Served, Some(answers)) = (look, answers) {
                return Some(answers.clone());
            }
            if let Some(old) = moved {
                return Some(Reason::Stale(old.display().to_string()));
            }
        }
        None
    }
}
