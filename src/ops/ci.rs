//! CI project selection, shard planning, and verification. A Cargo trial uses the workspace checks.
//! A native project supplies its policy and can bind a plan across hosts.

pub(crate) mod supply;

use std::{cmp::Reverse, collections::BinaryHeap, path::Path};

use super::query::{Answer, Request, Session};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    exec,
    format::ci::{Context, Item, ItemEnd, Plan, Record, Unit},
    model::hash::FastMap,
    project::{self, Root},
    sys::rt,
    toolchain::Mode,
};

/// The least recorded work of a shard, in microseconds: the start of a CI job costs tens of seconds.
const SHARD: u64 = 30_000_000;

/// The project that `sr ci` checks, and what it declares for a check to cover.
#[derive(Debug)]
pub struct Declared {
    /// The project. Unsharded CI of a Cargo workspace prepares its trial.
    pub project: project::Project,
    /// Whether it is native, and so supplies the policy. A trial takes the default checks.
    pub native: bool,
    /// Each target of `[toolchain] targets`.
    pub targets: Vec<String>,
    /// Each fuzz crate, as `package/crate`.
    pub fuzz: Vec<String>,
    /// The target of each check that names none. `None` when the project lists no target, or its toolchain is not found.
    pub here: Option<String>,
}

/// The project of `request.start`, as `sr ci` checks it. `trial` prepares the trial of a Cargo workspace.
pub async fn declared(runtime: &rt::Context, request: &Request<'_>, trial: bool) -> Answer<Declared> {
    Session::found(runtime, request, async |session, root| {
        let mut root = root.clone();
        let native = root.trial.is_none();
        if trial {
            root = session.lower(runtime, (request.start, request.locked), root).await?;
        }
        let (project, _) = project::load_in(runtime, &mut session.engine, &root).await?;
        let mut fuzz = Vec::new();
        for package in &project.packages {
            let package = package.decode()?;
            let names = project.names.read();
            let crates = (package.crates.iter()).filter(|krate| krate.kind == project::CrateKind::Fuzz);
            fuzz.extend(crates.map(|krate| format!("{}/{}", names.text(package.name), names.text(krate.name))));
        }
        let targets =
            (project.settings.toolchain.as_ref()).map_or_else(Vec::new, |toolchain| toolchain.targets.clone());
        // The first check reports an unknown toolchain.
        let here = match &project.settings.default_target {
            _ if targets.is_empty() => None,
            Some(target) => Some(crate::toolchain::portable::split(target)?.0.to_owned()),
            None => (session.toolchain(runtime, &root).await.ok()).map(|found| found.host.clone()),
        };
        Ok(Declared {
            project,
            native,
            targets,
            fuzz,
            here,
        })
    })
    .await
}

/// One request of an obligation of a plan.
#[derive(Debug)]
pub struct Wanted {
    /// The obligation.
    pub obligation: &'static str,
    /// Whether the obligation is one item for all of its requests: the unused-dependency invariant of `features`
    /// needs the facts of each of its contexts.
    pub whole: bool,
    /// The context of a check, or of a run of tests, that takes one.
    pub context: Option<crate::plan::Context>,
    /// The request.
    pub request: crate::plan::Request,
    /// The words of its command, when they select the roots of its items.
    pub selector: Option<project::Selector>,
    /// The mode of its build.
    pub mode: Mode,
}

/// The inputs that bind a plan across hosts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    /// The commit of `HEAD`.
    pub head: String,
    /// The digest of each path where the worktree differs from `HEAD`, with its content.
    pub overlay: B3,
    /// The identity of the build toolchain.
    pub toolchain: B3,
    /// Each path where the worktree differs from `HEAD`, as text, for people.
    pub paths: Vec<String>,
}

/// The context of an item for the context `context` of a check or of a run of tests.
#[must_use]
pub fn context(context: &crate::plan::Context) -> Context {
    let request = &context.request;
    Context {
        package: request.packages[0].clone(),
        policy: context.name.clone(),
        tests: request.tests,
        target: request.target.clone(),
        msrv: request.msrv.as_ref().map(ToString::to_string),
        isolated: request.isolated,
        default_features: request.default_features,
        all_features: request.all_features,
        features: context.features().to_vec(),
    }
}

/// The plan of `sr ci` for the project containing `request.start`, on at most `shards` shards, for the obligations
/// `policy`, each `planned` or `missing` as `obligations` states. A weight in `recorded`, from the shard records of an
/// earlier run, replaces the weight of its item. The plan comes with the SR4022 warning of each root that gets no
/// item. SR5001 when no store is configured, and SR5034 when no git worktree binds the source.
pub async fn plan(
    runtime: &rt::Context,
    request: &Request<'_>,
    (wanted, single): (&[Wanted], &[&'static str]),
    (policy, obligations, shards): (&[String], Vec<(String, bool)>, u32),
    recorded: &FastMap<B3, u64>,
) -> Answer<(Plan, Vec<Diagnostic>)> {
    Session::stored(runtime, request, "plan CI", async |session, root, store| {
        session.lend_resolves(request.locked);
        let planned = planned(session, runtime, (root, &store), (wanted, single, shards)).await;
        planned.map(|(bound, mut items, unchecked)| {
            if !recorded.is_empty() {
                for item in &mut items {
                    if let Some(&weight) = recorded.get(&item.id()) {
                        item.weight = weight;
                    }
                }
            }
            let mut plan = Plan {
                subrosa: crate::VERSION.to_owned(),
                shards,
                head: bound.head,
                overlay: bound.overlay,
                toolchain: bound.toolchain,
                policy: policy.to_vec(),
                obligations,
                items,
            };
            plan.shards = assign(&mut plan.items, shards);
            (plan, unchecked)
        })
    })
    .await
}

/// The inputs that bind a plan of the project containing `request.start`. SR5034 when no git worktree
/// binds the source.
pub async fn bound(runtime: &rt::Context, request: &Request<'_>) -> Answer<Bound> {
    Session::stored(runtime, request, "check a plan of CI", async |session, root, store| {
        bind(session, runtime, (root, &store)).await
    })
    .await
}

/// The inputs that bind a plan of the project at `root`, and its items: one for each root of each request of `wanted`
/// that its words take, one for each whole obligation, then one for each obligation of `single`. A root that the check
/// of its context leaves out gets no item, and one SR4022 warning ([`super::query::unstable`]). An item weighs the
/// recorded microseconds of its unit in the last of at most `shards` saved builds of its request that holds the unit.
/// So the cost follows the shards, not the history of the store. An item with no record weighs 0.
async fn planned(
    session: &mut Session,
    runtime: &rt::Context,
    (root, store): (&Root, &Path),
    (wanted, single, shards): (&[Wanted], &[&'static str], u32),
) -> Result<(Bound, Vec<Item>, Vec<Diagnostic>), Vec<Diagnostic>> {
    let bound = bind(session, runtime, (root, store)).await?;
    // Each saved build of this store, by its root packages, the last verified first. A shard keys the build of its
    // request with its selection, so a plan reads each selection of a request.
    let mut recorded: FastMap<Vec<String>, Vec<_>> = FastMap::default();
    for key in session.engine.keys::<exec::Built>() {
        if key.0 == *root && key.2.1 == store {
            recorded.entry(key.1.packages.clone()).or_default().push(key);
        }
    }
    let (mut items, mut whole) = (Vec::new(), Vec::<(&str, u64)>::new());
    let mut unchecked = Vec::new();
    for wanted in wanted {
        let key = crate::plan::Plan::key(root, &wanted.request, wanted.mode);
        let units = session.engine.get::<crate::plan::Plan>(runtime, &key).await?;
        let builds = (recorded.get(&wanted.request.packages).into_iter().flatten())
            .filter(|(_, request, (mode, _))| *mode == wanted.mode && request.whole() == wanted.request);
        let mut weights: FastMap<B3, u64> = FastMap::default();
        for key in builds.take(shards as usize) {
            if (units.roots.iter()).all(|root| weights.contains_key(&units.units[root.index()].id)) {
                break;
            }
            if let Some(outcome) = session.engine.saved::<exec::Built>(runtime, key).await {
                for (unit, micros) in outcome.durations() {
                    weights.entry(unit).or_insert(micros);
                }
            }
        }
        // A test item also weighs the last recorded run of its unit, or 1 ms with no record, as `sr test`
        // weighs it. An item with no recorded action and no recorded run stays unknown.
        if matches!(wanted.obligation, "test" | "fuzz") {
            let histories = {
                let names = session.engine.names().read();
                exec::histories(&units, &names, &crate::store::workspace(&root.dir))
            };
            let (of, keys): (Vec<usize>, Vec<String>) = histories.into_iter().unzip();
            let held = crate::store::Store::new(store.to_path_buf());
            let runs = runtime.blocking(0, move || exec::last_runs(&held, &keys)).await;
            for (unit, run) in of.into_iter().zip(runs) {
                let id = units.units[unit].id;
                match run {
                    Some((micros, _)) => *weights.entry(id).or_default() += micros,
                    None => {
                        if let Some(weight) = weights.get_mut(&id) {
                            *weight += 1000;
                        }
                    }
                }
            }
        }
        if wanted.whole {
            let weight = weights.values().sum::<u64>();
            match whole
                .iter_mut()
                .find(|(obligation, _)| *obligation == wanted.obligation)
            {
                Some((_, total)) => *total += weight,
                None => whole.push((wanted.obligation, weight)),
            }
            continue;
        }
        let mut unstable = vec![None; units.units.len()];
        // A run of tests leaves no root out, as `sr test` leaves none out.
        if wanted.mode == Mode::Check {
            let compiler = session.engine.get::<crate::plan::Compiler>(runtime, &key).await?;
            unstable = super::query::unstable(&mut session.engine, runtime, root, (&units, compiler.nightly())).await?;
            let names = session.engine.names().read();
            for (unit, attribute) in units.units.iter().zip(&unstable) {
                let Some(attribute) = attribute else {
                    continue;
                };
                let warning = super::query::unchecked(&names, unit, (attribute, &compiler));
                if !unchecked.contains(&warning) {
                    unchecked.push(warning);
                }
            }
        }
        let context = wanted.context.as_ref().map(context);
        let settings = session.engine.get::<project::TestTable>(runtime, root).await?;
        let select = settings.select.as_ref().filter(|_| wanted.obligation == "test");
        let names = session.engine.names().read();
        let chosen: Vec<_> = (wanted.selector.iter().chain(select))
            .map(|selector| exec::chosen(&units, &names, selector))
            .collect();
        for root in (units.roots.iter()).filter(|root| unstable[root.index()].is_none()) {
            let unit = &units.units[root.index()];
            if chosen.iter().any(|chosen| !chosen.contains(&unit.id)) {
                continue;
            }
            items.push(Item {
                shard: 0,
                obligation: wanted.obligation.to_owned(),
                weight: weights.get(&unit.id).copied().unwrap_or_default(),
                context: context.clone(),
                unit: Some(Unit {
                    id: unit.id,
                    package: names.text(unit.package).to_owned(),
                    krate: names.text(unit.krate).to_owned(),
                    kind: unit.kind.as_str().to_owned(),
                    test: unit.harness,
                }),
            });
        }
    }
    let single = single.iter().map(|&obligation| (obligation, 0));
    for (obligation, weight) in whole.into_iter().chain(single) {
        items.push(Item {
            shard: 0,
            obligation: obligation.to_owned(),
            weight,
            context: None,
            unit: None,
        });
    }
    Ok((bound, items, unchecked))
}

/// The source of the project containing `request.start`, which binds the plan of a bundle on a host that runs no
/// compile, as `source` gives it. SR5034 when no git worktree binds the source.
pub async fn sourced(runtime: &rt::Context, request: &Request<'_>) -> Answer<(String, B3, Vec<String>)> {
    Session::stored(runtime, request, "check a bundle", async |_, root, store| {
        source(runtime, (root, &store)).await
    })
    .await
}

/// The inputs that bind a plan of the project at `root`: its [`source`], and the identity of the build toolchain.
async fn bind(
    session: &mut Session,
    runtime: &rt::Context,
    (root, store): (&Root, &Path),
) -> Result<Bound, Vec<Diagnostic>> {
    let (head, overlay, paths) = source(runtime, (root, store)).await?;
    let found = session.toolchain(runtime, root).await?;
    Ok(Bound {
        head,
        overlay,
        toolchain: found.identity.digest(),
        paths,
    })
}

/// The source of the project at `root`, from one comparison with `HEAD`: the commit of `HEAD`, the overlay of the
/// worktree, and each path where the worktree differs from `HEAD`, as text. SR5034 when no git worktree binds the
/// source.
async fn source(
    runtime: &rt::Context,
    (root, store): (&Root, &Path),
) -> Result<(String, B3, Vec<String>), Vec<Diagnostic>> {
    let unbound = |why: String| {
        let error = Diagnostic::error("SR5034", format!("`sr ci` cannot bind its plan to a source: {why}"));
        vec![error.help("plan and run each shard in a git worktree of the commit to check")]
    };
    let (compared, _) = super::since::compared(runtime, &root.dir, store, "HEAD").await;
    let comparison = compared.map_err(|unavailable| unbound(unavailable.message()))?;
    let head = (comparison.head.as_ref()).map_or_else(|| comparison.base.to_string(), ToString::to_string);
    let paths = (comparison.changes.iter())
        .map(|change| String::from_utf8_lossy(&change.path).into_owned())
        .collect();
    let overlay = runtime.blocking(0, move || crate::vcs::overlay(&comparison)).await;
    let overlay = overlay.map_err(|error| unbound(error.to_string()))?;
    Ok((head, overlay, paths))
}

/// Gives each item of `items` its shard, on at most `most` shards, and returns the count of shards. An item with no
/// recorded weight weighs the mean of the others, or 1 µs. Each shard gets at least one item and [`SHARD`] of recorded
/// work, or with no recorded weight, there are `most` shards, at most one for each item.
fn assign(items: &mut [Item], most: u32) -> u32 {
    let (sum, known) = items
        .iter()
        .filter(|item| item.weight != 0)
        .fold((0_u128, 0_u128), |(sum, count), item| {
            (sum + u128::from(item.weight), count + 1)
        });
    let mean = sum.checked_div(known).unwrap_or(1);
    let total = sum + mean * (items.len() as u128 - known);
    let mean = u64::try_from(mean).expect("the mean of u64 weights fits in u64");
    for item in items.iter_mut().filter(|item| item.weight == 0) {
        item.weight = mean;
    }
    let most = most.min(u32::try_from(items.len()).unwrap_or(u32::MAX)).max(1);
    let shards = if known == 0 {
        most
    } else {
        most.min(u32::try_from(total.div_ceil(u128::from(SHARD))).unwrap_or(u32::MAX))
    };
    if shards == 1 {
        for item in items {
            item.shard = 1;
        }
        return 1;
    }
    let ids: Vec<B3> = items.iter().map(Item::id).collect();
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| (items[b].weight.cmp(&items[a].weight)).then_with(|| ids[a].cmp(&ids[b])));
    let mut loads: BinaryHeap<_> = (1..=shards).map(|shard| Reverse((0_u128, shard))).collect();
    for at in order {
        let mut lightest = loads.peek_mut().expect("each plan has a shard");
        let Reverse((load, shard)) = &mut *lightest;
        items[at].shard = *shard;
        *load += u128::from(items[at].weight);
    }
    shards
}

/// How one item of a plan verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verified {
    /// The one record of its shard binds the plan, ended, and covers its work, which ran or reused its result.
    Verified,
    /// Its work failed, or more than one record gives it a result.
    Failed,
    /// Its work, or the record of its shard, did not end.
    Cancelled,
    /// No record of the plan covers it with a result.
    Missing,
}

impl Verified {
    /// Its name in a record and in a table.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Missing => "missing",
        }
    }
}

/// The verification of one item of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The index of the item in the plan.
    pub item: usize,
    /// How it verified.
    pub status: Verified,
    /// The result key of each action of its work.
    pub results: Vec<B3>,
    /// Why it did not verify.
    pub why: Option<String>,
    /// The `item-end` record of the item in the records of a run of the base commit, when they give it one.
    pub base: Option<ItemEnd>,
}

/// The coverage of `plan` by `records`: one row for each item, in plan order, and each obligation of its policy that
/// the plan does not state `planned`. An item verifies only when one record of its shard binds the digest of the plan,
/// its source, and its toolchain, ends with the item count of the shard, holds no build with an announced action that
/// did not end once, and gives the item one `item-end` record that ran or reused its work, with a result key for the
/// work of a unit. With `native`, the target of the plan of a bundle, a record of another host covers nothing. A test
/// count or an exit code proves nothing. Each row also keeps the `item-end` record of its item in `base`, the records
/// of a run of the base commit, and that record changes no status.
#[must_use]
pub fn verify<'p>(
    plan: &'p Plan,
    (records, base): (&[Record], &[ItemEnd]),
    native: Option<&str>,
) -> (Vec<Row>, Vec<&'p str>) {
    let digest = plan.digest();
    let ids: FastMap<B3, usize> = (plan.items.iter().enumerate())
        .map(|(at, item)| (item.id(), at))
        .collect();
    let mut assigned = FastMap::<u32, Receipts<'_>>::default();
    for item in &plan.items {
        assigned.entry(item.shard).or_default().items += 1;
    }
    for record in records {
        if let Some(shard) = assigned.get_mut(&record.shard) {
            if record.plan == digest && record.shards == plan.shards {
                shard.record = Some(record);
                shard.matching += 1;
            } else {
                shard.record.get_or_insert(record);
            }
        }
    }
    let shards: FastMap<_, _> = assigned
        .into_iter()
        .map(|(shard, receipts)| (shard, receipts.check(shard, plan, &ids, native)))
        .collect();
    let covered = by_item(
        (&ids, plan.items.len()),
        shards.values().flatten().flat_map(|record| &record.ends),
    );
    let outcomes = by_item((&ids, plan.items.len()), base);
    let rows = (plan.items.iter().zip(covered).zip(outcomes).enumerate())
        .map(|(at, ((item, covered), outcome))| {
            let row = |status, results: &[B3], why: Option<String>| Row {
                item: at,
                status,
                results: results.to_vec(),
                why,
                base: match outcome {
                    (Some(ended), false) => Some(ended.clone()),
                    _ => None,
                },
            };
            let why = |why: &str| Some(why.to_owned());
            match (&shards[&item.shard], covered) {
                (Err((status, reason)), _) => row(*status, &[], Some(reason.clone())),
                (Ok(_), (_, true)) => row(Verified::Failed, &[], why("it has two `item-end` records")),
                (Ok(_), (None, _)) => row(Verified::Missing, &[], why("the record of its shard does not cover it")),
                (Ok(_), (Some(ended), _)) => match ended.status.as_str() {
                    "ran" | "reused" if item.unit.is_some() && ended.results.is_empty() => {
                        row(Verified::Missing, &[], why("its `item-end` record names no result"))
                    }
                    "ran" | "reused" => row(Verified::Verified, &ended.results, None),
                    "cancelled" => row(Verified::Cancelled, &ended.results, why("its work did not end")),
                    _ => row(Verified::Failed, &ended.results, why("its work failed")),
                },
            }
        })
        .collect();
    let planned = |name: &&str| (plan.obligations.iter()).any(|(known, planned)| *planned && known == name);
    let missing = (plan.policy.iter().map(String::as_str))
        .filter(|name| !planned(name))
        .collect();
    (rows, missing)
}

/// The item count and matching records of an assigned shard.
#[derive(Default)]
struct Receipts<'a> {
    items: u64,
    matching: usize,
    record: Option<&'a Record>,
}

impl<'r> Receipts<'r> {
    fn check(
        self,
        shard: u32,
        plan: &Plan,
        ids: &FastMap<B3, usize>,
        native: Option<&str>,
    ) -> Result<&'r Record, (Verified, String)> {
        let record = match (self.record, self.matching) {
            (Some(record), 1) => record,
            (Some(_), 0) => {
                return Err((
                    Verified::Missing,
                    format!("the record of shard {shard} is of another plan"),
                ));
            }
            (None, _) => return Err((Verified::Missing, format!("no record of shard {shard}"))),
            (_, n) => {
                return Err((
                    Verified::Failed,
                    format!("{n} records of shard {shard} give it more than one result"),
                ));
            }
        };
        let count = self.items;
        let differs = |input: &str| {
            Err((
                Verified::Missing,
                format!("the record of shard {shard} names another {input}"),
            ))
        };
        if (&record.head, record.overlay) != (&plan.head, plan.overlay) {
            return differs("source");
        }
        if record.toolchain != plan.toolchain {
            return differs("build toolchain");
        }
        if native.is_some_and(|target| record.host.as_deref() != Some(target)) {
            return differs("host");
        }
        let theirs = |at: &usize| plan.items[*at].shard != shard;
        if (record.ends.iter()).any(|ended| ids.get(&ended.item).is_none_or(theirs)) {
            return differs("assignment");
        }
        match (record.items, record.incomplete.first()) {
            (None, _) => Err((Verified::Cancelled, format!("the record of shard {shard} did not end"))),
            (Some(items), _) if items != count => {
                let why = format!(
                    "the record of shard {shard} ends with an item count of {items}, and the plan gives it {count}"
                );
                Err((Verified::Missing, why))
            }
            (Some(_), Some(krate)) => {
                let incomplete = record.incomplete.len();
                let why =
                    format!("a build of shard {shard} did not end {incomplete} of its actions once, as `{krate}`");
                Err((Verified::Cancelled, why))
            }
            (Some(_), None) => Ok(record),
        }
    }
}

/// The `item-end` record that `ends` give each of the `items` items of a plan, by its index in `ids`, and whether a
/// second one gives it.
fn by_item<'c>(
    (ids, items): (&FastMap<B3, usize>, usize),
    ends: impl IntoIterator<Item = &'c ItemEnd>,
) -> Vec<(Option<&'c ItemEnd>, bool)> {
    let mut covered = vec![(None, false); items];
    for ended in ends {
        if let Some(slot) = ids.get(&ended.item).map(|&at| &mut covered[at]) {
            *slot = (Some(ended), slot.0.is_some());
        }
    }
    covered
}
