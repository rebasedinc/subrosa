//! `sr ci` runs each check through its owning command in one session. A Cargo trial checks and tests the workspace.
//! A native root declares the checks in `[policy] required`. Local use and CI use run the same
//! commands, so both report the same diagnostics and the same drift. `--plan` splits the checks into items on shards,
//! `--partition` runs one shard of such a plan, and `sr ci verify` checks that the records of the shards cover it.

use std::{
    cell::RefCell,
    fmt::Write as _,
    io::{Read, Write},
    path::Path,
    time::Instant,
};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format,
    args::Parsed,
    export, fail, fmt,
    plan::{self, Set},
    query::inputs,
    records,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{Engine, inputs::Variables},
    exec::Class,
    format::{
        ci::{self as plans, Item, Plan},
        events::End,
    },
    model::hash::FastMap,
    ops::{
        ci::{self, Wanted},
        export::Checked,
        query::{self, Held, Request},
    },
    project::CrateKind,
    sys::rt,
    toolchain::Mode,
};

/// The obligations of a root with no `required`.
const DEFAULT: &[&str] = &["check", "test"];
/// The options of a plan or a shard of `sr ci`, which `sr test` takes for the obligation `test`, and the bundle of `sr
/// test`.
const SHARDED: [&str; 8] = [
    "plan",
    "shards",
    "weights",
    "partition",
    "plan-file",
    "record",
    "bundle",
    "run-bundle",
];
/// The options that `--run-bundle` does not take: those of a plan and of the build, which its bundle fixes, and those of
/// an edit.
const UNRUN: [&str; 18] = [
    "plan",
    "shards",
    "weights",
    "plan-file",
    "bundle",
    "coverage",
    "sanitize",
    "package",
    "workspace",
    "target",
    "profile",
    "release",
    "features",
    "all-features",
    "no-default-features",
    "isolated",
    "edits",
    "accept",
];
/// The options that `--bundle` does not take: those of a shard, `--coverage`, whose report needs the tools of a
/// toolchain where the tests run, and those of an edit.
const UNBUNDLED: [&str; 8] = [
    "unset-env",
    "plan",
    "partition",
    "plan-file",
    "record",
    "coverage",
    "edits",
    "accept",
];
/// The options that name what `sr test` does with a plan: plan it, run a shard of it, bundle it, or run a bundle.
const PLANNED: [&str; 4] = ["plan", "partition", "bundle", "run-bundle"];
/// The words that keep out each test that compiles when it runs: the doctests of a library and the cases of a `ui`
/// crate. A bundle holds none of them.
const COMPILED: &str = "!kind:doctest !kind:ui";
/// What a plan fixes, so that `sr test --plan` and `sr test --partition` take none of it: its tests and its runs.
const FIXED: [&str; 5] = ["fixture", "failed", "since", "bless", "no-run"];
/// The words of the command of the obligation `fuzz`, `sr test kind:fuzz`, which replays each corpus.
const FUZZ: &str = "kind:fuzz";
/// Why `targets` has nothing to check.
const NO_TARGET: &str = "`[toolchain] targets` names no target";
/// Why `msrv` has nothing to check.
const NO_MINIMUM: &str = "no member states `rust-version`, so no minimum compiler is known";
/// Why `fuzz` has nothing to replay: no fuzz crate.
const NO_FUZZ_CRATE: &str = "no member has a fuzz crate";
/// Why `fuzz` has nothing to replay: no input.
const NO_INPUT: &str = "no fuzz crate of a member has an input in its corpus";
/// What each command of `sr ci` takes from it: the session of `sr ci`, with `--partition`, the shard
/// that it runs, which keeps how the work of each of its items ended, and with `--run-bundle`, the file of
/// the bundle and its bundle, whose run units run in place of a build of `sr test`.
pub(super) struct Ci {
    pub(super) held: Held,
    shard: Option<Shard>,
    bundle: Option<crate::exec::Runnable>,
}

/// A shard of a plan of `sr ci`: the plan, the number of the shard, the target triple of this host for the shard of a
/// bundle, and how the work of each item of the plan ended, by its index: `None` until a command of the shard covers
/// it. With `--record`, the file of the shard record, and the event records of each build of the shard so far.
struct Shard {
    plan: Plan,
    number: u32,
    host: Option<String>,
    ended: RefCell<Vec<Option<Ended>>>,
    record: Option<(String, RefCell<String>)>,
}

/// How the work of an item ended, as [`crate::exec::Covered`] gives it, the result key of each of its actions, and the
/// recorded microseconds of its work.
type Ended = (Option<End>, Vec<B3>, u64);

impl Ci {
    /// The units of the items of the shard of `obligation` in `context`: the roots that its command checks. `None` with
    /// no shard, or for an item of the whole obligation, so that the command checks each root.
    pub(super) fn selected(&self, obligation: &str, context: Option<&crate::plan::Context>) -> Option<Vec<B3>> {
        let shard = self.shard.as_ref()?;
        let mine = shard.items().filter(|(_, item)| item.obligation == obligation);
        if mine.clone().any(|(_, item)| item.unit.is_none()) {
            return None;
        }
        let context = context.map(ci::context);
        let units = mine.filter(|(_, item)| item.context == context);
        Some(units.filter_map(|(_, item)| Some(item.unit.as_ref()?.id)).collect())
    }

    /// Keeps how the work of each root of `run`, a build of the command of `obligation` in `context`, ended, for the
    /// items of the shard. An item of the whole obligation takes the worst end of each root of each of its commands, and
    /// weighs each action of each of them, as a plan weighs it.
    /// With `--record`, it also keeps the event records of the build: the stream that JSON output writes as it comes.
    pub(super) fn cover(&self, obligation: &str, context: Option<&crate::plan::Context>, run: &query::Build) {
        let Some(shard) = &self.shard else {
            return;
        };
        let header = (run.report.feed.as_deref()).and_then(|feed| feed.header.get());
        if let (Some((_, records)), Some(header)) = (&shard.record, header) {
            let mut records = records.borrow_mut();
            records.push_str(&super::records::actions(header));
            let events = (run.report.log.events.iter().enumerate()).map(|(at, event)| (at as u64, *event));
            records.push_str(&super::live::events(header, events, &mut vec![0; header.crates.len()]));
        }
        let (covered, context) = (&run.covered, context.map(ci::context));
        let mut ended = shard.ended.borrow_mut();
        for (at, item) in shard.items().filter(|(_, item)| item.obligation == obligation) {
            match &item.unit {
                None => {
                    let (end, keys, weight) = ended[at].get_or_insert((Some(End::Reused), Vec::new(), 0));
                    for root in covered {
                        *end = worse(*end, root.end);
                        keys.extend(&root.keys);
                    }
                    *weight += (run.outcome.iter())
                        .flat_map(|outcome| outcome.durations().into_values())
                        .sum::<u64>();
                }
                Some(unit) if item.context == context => {
                    if let Some(root) = covered.iter().find(|root| root.unit == unit.id) {
                        ended[at] = Some((root.end, root.keys.clone(), root.micros));
                    }
                }
                Some(_) => {}
            }
        }
    }
}

impl Shard {
    /// Each item of the shard, with its index in the plan.
    fn items(&self) -> impl Clone + Iterator<Item = (usize, &Item)> {
        (self.plan.items.iter().enumerate()).filter(move |(_, item)| item.shard == self.number)
    }

    /// Ends each item of the whole obligation `obligation`, whose command failed unless it `passed`. An item that no
    /// command covered, as the item of `fmt`, ran.
    fn command(&self, obligation: &str, passed: bool) {
        let mut ended = self.ended.borrow_mut();
        for (at, _) in self
            .items()
            .filter(|(_, item)| item.obligation == obligation && item.unit.is_none())
        {
            let (end, ..) = ended[at].get_or_insert((Some(End::Ran), Vec::new(), 0));
            if !passed {
                *end = Some(End::Failed);
            }
        }
    }

    /// With `--record`, writes the `shard` record that starts the shard record to its file. SR5042 when it cannot.
    fn start(&self) -> Result<(), Failed> {
        let Some((file, _)) = &self.record else {
            return Ok(());
        };
        let written = std::fs::write(file, plans::shard(&self.plan, self.number, self.host.as_deref()));
        written.map_err(|error| (vec![unwritten(file, &error)], EXIT_FAILED))
    }

    /// With `--record`, appends the event records of each build, then `rest`, to the file of the shard record. SR5042
    /// when it cannot.
    fn finish(&self, rest: &str) -> Option<Diagnostic> {
        let (file, events) = self.record.as_ref()?;
        let lines = events.take() + rest;
        let opened = std::fs::OpenOptions::new().append(true).open(file);
        let error = opened.and_then(|mut opened| opened.write_all(lines.as_bytes())).err()?;
        Some(unwritten(file, &error))
    }

    /// How the work of item `at` of the plan ended: `ran`, `reused`, `failed`, or `cancelled` when it did not end.
    fn status(&self, at: usize) -> &'static str {
        match self.ended.borrow()[at] {
            Some((Some(End::Ran), ..)) => "ran",
            Some((Some(End::Reused), ..)) => "reused",
            Some((Some(End::Failed), ..)) => "failed",
            _ => "cancelled",
        }
    }
}

/// SR5042: `--record` cannot write the shard record `file`.
fn unwritten(file: &str, error: &std::io::Error) -> Diagnostic {
    Diagnostic::error("SR5042", format!("cannot write the shard record `{file}`: {error}"))
        .help("give `--record` a file in a directory that subrosa can write")
}

/// The worse of the ends `a` and `b` of the work of an item: a failure, then work that did not end, then a run, then a
/// reuse.
fn worse(a: Option<End>, b: Option<End>) -> Option<End> {
    let rank = |end: Option<End>| match end {
        Some(End::Failed) => 3,
        None | Some(End::Skipped) => 2,
        Some(End::Ran) => 1,
        Some(End::Reused) => 0,
    };
    if rank(b) > rank(a) { b } else { a }
}

/// One required check: an obligation, or the tests of a package in one context of its `test-features`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Check {
    obligation: &'static str,
    context: Option<crate::plan::Context>,
}

impl Check {
    /// The check of `obligation` with no context of its own.
    const fn of(obligation: &'static str) -> Self {
        Self {
            obligation,
            context: None,
        }
    }

    fn name(&self) -> String {
        named(self.obligation, self.context.as_ref())
    }

    /// Whether it holds the work of `item`. The contexts of `features` are one check, and so are those of `msrv`.
    fn holds(&self, item: &Item) -> bool {
        item.obligation == self.obligation
            && (self.obligation != "test" || item.context == self.context.as_ref().map(ci::context))
    }
}

/// The name of the check of `obligation`, or of its tests in `context`, such as `test in app: all`.
pub(super) fn named(obligation: &str, context: Option<&crate::plan::Context>) -> String {
    match context {
        Some(context) => format!("{obligation} in {}", context.label()),
        None => obligation.to_owned(),
    }
}

/// How an obligation ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Passed,
    Failed,
    /// subrosa cannot run it, for this reason.
    Missing(String),
}

impl Status {
    /// Its name in a record.
    const fn as_str(&self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Missing(_) => "missing",
        }
    }
}

/// `sr ci`: reads the policy once, then runs the command of each obligation in the order of the manifest table of its
/// values, then `export`, each in the session of the first. Each command writes its own output and its own diagnostics.
/// Each context of the `test-features` of a package runs its tests as a check of its own, after `test` or in its place.
/// Then SR4032 names each other declared context. SR5030 when an obligation failed or is missing. `--plan` prints the
/// items of the obligations on their shards instead. `--partition` runs the items of one shard of a plan, after it
/// checks that the plan binds the inputs of this checkout (SR5036), and writes how the work of each item ended. With
/// `--record`, it also writes its shard record to a file, and keeps the output of its format: the human output and the
/// GitHub annotations of a CI job. Both imply `--locked`: they read the committed lock and write none, so a lock that
/// needs a change is SR6008. `--weights` gives a plan the weights that the shard records of an earlier run recorded.
/// With `only`, the plan and the shards hold that one obligation in place of the policy of the project, for its own
/// command.
pub(super) async fn ci(
    runtime: &rt::Context,
    (parsed, only): (&Parsed, Option<&'static str>),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let started = Instant::now();
    let command = command(only);
    if only.is_some() || sharded(parsed) {
        fixed(parsed, &command)?;
    }
    let bundle = bundle(parsed)?;
    let unbundled = unbundled(parsed)?;
    let planning = bundle.is_some() || parsed.flag("plan");
    let shards = shards(parsed, planning)?;
    let (recorded, mut warned) = weights(parsed, planning, &command)?;
    let shard = shard(
        parsed,
        (planning, &command),
        unbundled.as_ref().map(|runnable| &runnable.bundle.plan),
    )?;
    // A plan and each of its shards read the committed lock and write none, so each shard runs the lock of the plan.
    let implied = (planning || shard.is_some() || unbundled.is_some()).then(|| locked(parsed));
    let parsed = implied.as_ref().unwrap_or(parsed);
    let inputs = inputs(parsed)?;
    let ci = Ci {
        held: Held::default(),
        shard,
        bundle: unbundled,
    };
    let request = Request {
        locked: parsed.flag("locked"),
        held: Some(&ci.held),
        ..inputs.request()
    };
    let trial = only.is_none() && !sharded(parsed);
    let declared = rt::boxed(|| ci::declared(runtime, &request, trial)).await.result;
    let declared = declared.and_then(|declared| {
        let contexts = match (declared.native, only) {
            (true, None) => crate::plan::contexts(&declared.project, None)?,
            _ => Vec::new(),
        };
        Ok((declared, contexts))
    });
    let mut ended = Vec::new();
    let only = only.map(|name| [name]);
    let ran = match &declared {
        Ok((declared, contexts)) => {
            let project = &declared.project;
            let required = match (&only, project.settings.required.as_slice()) {
                (Some(only), _) => only.as_slice(),
                (None, []) => DEFAULT,
                (None, required) => required,
            };
            let mut wanted = Vec::new();
            for &obligation in crate::project::REQUIRED {
                let stated = required.contains(&obligation);
                wanted.extend(stated.then(|| Check::of(obligation)));
                if obligation == "test" {
                    // The check `test` covers each context that turns on what the default features turn on.
                    let others =
                        (contexts.iter()).filter(|context| !context.request.isolated && !(stated && context.default));
                    let (tested, untested): (Vec<_>, Vec<_>) = others.cloned().partition(|context| context.tested);
                    let tests = stated || !tested.is_empty();
                    warned.extend(self::untested(&untested).filter(|_| tests && ci.shard.is_none()));
                    wanted.extend(tested.into_iter().map(|mut context| {
                        context.request.tests = true;
                        Check {
                            obligation,
                            context: Some(context),
                        }
                    }));
                }
            }
            // A required check with nothing to do is missing. A corpus that does not read keeps `fuzz`, so that its replay
            // reports the error.
            let mut missing: Vec<Missing> = Vec::new();
            if required.contains(&"fuzz") {
                missing.extend(match rt::boxed(|| query::fuzzed(runtime, &request)).await.result {
                    Ok((0, _)) => Some(("fuzz", NO_FUZZ_CRATE)),
                    Ok((_, 0)) => Some(("fuzz", NO_INPUT)),
                    _ => None,
                });
            }
            if declared.targets.is_empty() {
                missing.push(("targets", NO_TARGET));
            }
            if required.contains(&"msrv") && crate::plan::minimums(project, None).is_ok_and(|all| all.is_empty()) {
                missing.push(("msrv", NO_MINIMUM));
            }
            // A native project checks its tracked exports. A Cargo trial reads those files as inputs.
            if only.is_none() && declared.native {
                wanted.push(Check::of("export"));
                warned.extend(uncovered(declared, required).filter(|_| ci.shard.is_none()));
            }
            let contexts = wanted.iter().filter(|check| check.context.is_some());
            let policy: Vec<String> = (required.iter().map(|&name| name.to_owned()))
                .chain(contexts.map(Check::name))
                .collect();
            super::reports(&warned, format, environment, (stdout, stderr));
            let wanted = (&wanted[..], &missing[..], !declared.fuzz.is_empty());
            if planning {
                let weighed = (policy.as_slice(), shards, &recorded);
                let what = (parsed, &request, bundle.is_some());
                match rt::boxed(|| planned(runtime, what, wanted, weighed)).await {
                    Ok(((plan, unchecked), statuses)) => {
                        super::reports(&unchecked, format, environment, (stdout, stderr));
                        ended = statuses;
                        match &bundle {
                            Some(file) => {
                                let io = (&mut *stdout, &mut *stderr);
                                rt::boxed(|| bundled(runtime, (parsed, &ci), (file, &plan), (format, environment), io))
                                    .await
                                    .map(|()| Some(plan))
                            }
                            None => Ok(Some(plan)),
                        }
                    }
                    Err((errors, code)) => {
                        Err((errors.into_iter().map(|error| implies(error, &command)).collect(), code))
                    }
                }
            } else {
                let checked = match (&ci.shard, &ci.bundle) {
                    // A shard above the shard count of the plan holds no item, so it runs nothing and binds nothing.
                    (Some(shard), _) if shard.number > shard.plan.shards => shard.start(),
                    (Some(shard), _) => {
                        rt::boxed(|| bound(runtime, &request, (&shard.plan, &policy, ci.bundle.is_some()), &command))
                            .await
                            .and_then(|()| shard.start())
                    }
                    (None, Some(runnable)) => {
                        rt::boxed(|| bound(runtime, &request, (&runnable.bundle.plan, &policy, true), &command)).await
                    }
                    (None, None) => Ok(()),
                };
                if let (Ok(()), Some(shard), Format::Json) = (&checked, &ci.shard, format) {
                    let record = plans::shard(&shard.plan, shard.number, shard.host.as_deref());
                    super::emit(stdout, record.as_bytes());
                }
                if checked.is_ok() {
                    let io = (&mut *stdout, &mut *stderr);
                    let modes = (format, environment, command.as_str());
                    ended = rt::boxed(|| run(runtime, parsed, &ci, wanted, modes, io)).await;
                }
                checked.map(|()| None)
            }
        }
        Err(errors) => Err((errors.clone(), EXIT_FAILED)),
    };
    // The last command left the session, which saves the state and ends the store operation once.
    let (warnings, closed) = ci.held.close(runtime).await;
    super::reports(&warnings, format, environment, (stdout, stderr));
    let plan = ran?;
    closed.map_err(|errors| (errors, EXIT_FAILED))?;
    let item_ends = match (&plan, &ci.shard) {
        (Some(plan), _) => {
            print(plan, format, (stdout, stderr));
            None
        }
        (None, Some(shard)) => Some(covered(shard, &mut ended, format, stderr)),
        (None, None) => None,
    };
    // A plan runs no check, so each obligation that subrosa can check is `planned`.
    let shown = |status: &Status| match (status, &plan) {
        (Status::Passed, Some(_)) => "planned",
        (status, _) => status.as_str(),
    };
    // The checks of the step summary are those of `[policy] required`, which the shards of one obligation do not run.
    if let Some(github) = environment.github.filter(|_| only.is_none()) {
        for (check, status) in &ended {
            let status = match status {
                Status::Missing(reason) => format!("missing: {reason}"),
                _ => shown(status).to_owned(),
            };
            github.check(&check.name(), &status);
        }
    }
    let counted = |wanted: &str| ended.iter().filter(|(_, status)| status.as_str() == wanted).count();
    // The records of a plan hold the status of each obligation.
    let mut lines: String = match &plan {
        Some(_) => String::new(),
        None => (ended.iter())
            .map(|(check, status)| plans::obligation(&check.name(), status.as_str()))
            .collect(),
    };
    // A shard record ends with the `item-end` record of each item of the shard, its obligations, and its item count.
    let mut errors = Vec::new();
    if let (Some(item_ends), Some(shard)) = (item_ends, &ci.shard) {
        lines = item_ends + &lines + &plans::end(shard.items().count());
        errors.extend(shard.finish(&lines));
    }
    match format {
        Format::Json => super::emit(stdout, lines.as_bytes()),
        Format::Human if plan.is_some() || only.is_some() || ci.shard.is_some() => {}
        Format::Human => {
            let [passed, failed, missing] = ["passed", "failed", "missing"].map(counted);
            let (status, detail) = match (passed, failed, missing) {
                (0, 0, 0) => ("no work", String::new()),
                (passed, 0, 0) => ("passed", super::term::count(passed, "check")),
                _ => (
                    "failed",
                    ends(&[(passed, "passed"), (failed, "failed"), (missing, "missing")]),
                ),
            };
            super::term::outcome(stderr, "ci", status, started.elapsed(), &detail);
        }
    }
    let unmet: Vec<&(Check, Status)> = ended.iter().filter(|(_, status)| *status != Status::Passed).collect();
    if unmet.is_empty() {
        return match errors.is_empty() {
            true => Ok(()),
            false => Err((errors, EXIT_FAILED)),
        };
    }
    // The command of the one obligation reported why it failed.
    // A run already printed the failures of its checks. A missing check still needs its policy diagnostic.
    if only.is_some()
        || (format == Format::Human
            && plan.is_none()
            && ci.shard.is_none()
            && unmet.iter().all(|(_, status)| *status == Status::Failed))
    {
        return Err((errors, EXIT_FAILED));
    }
    let mut error = Diagnostic::error(
        "SR5030",
        format!(
            "{} of {} did not pass",
            unmet.len(),
            super::term::count(ended.len(), "required check")
        ),
    )
    .help("fix each failed check, or remove a check that subrosa cannot run from `[policy] required`");
    for (check, status) in unmet {
        let name = check.name();
        error = error.note(match status {
            Status::Missing(reason) => format!("`{name}` is missing: {reason}"),
            _ => format!("`{name}` failed"),
        });
    }
    errors.push(error);
    Err((errors, EXIT_FAILED))
}

/// A required check that has nothing to do, and why.
type Missing = (&'static str, &'static str);

/// The requests of the obligation `check`: each crate of each member, and with `fuzzed` each fuzz crate, in the profile
/// that gives it `cfg(fuzzing)`.
fn each_crate(parsed: &Parsed, fuzzed: bool) -> Result<Vec<crate::plan::Request>, Failed> {
    let request = plan::request(parsed, Mode::Check)?;
    let fuzz = fuzzed.then(|| crate::plan::Request {
        kinds: vec![CrateKind::Fuzz],
        profile: "fuzz".to_owned(),
        ..request.clone()
    });
    let kinds = crate::plan::KINDS.to_vec();
    Ok(std::iter::once(crate::plan::Request { kinds, ..request })
        .chain(fuzz)
        .collect())
}

/// The request of the obligation `doc`: the page of each member, as `sr doc --workspace --no-deps` builds it.
fn docs(parsed: &Parsed) -> Result<crate::plan::Request, Failed> {
    Ok(plan::request(parsed, Mode::Check)?.documented(false, false))
}

/// Runs the command of each obligation of `wanted`, each in the session of `ci`, and gives how each one ended. Each one
/// of `missing` has nothing to do. `fuzzed` tells whether a member has a fuzz crate. `export` gives nothing when git
/// tracks no path of the export. With a shard, each obligation with no item on it does not run.
async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    ci: &Ci,
    (wanted, missing, fuzzed): (&[Check], &[Missing], bool),
    (format, environment, command): (Format, Environment, &str),
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Vec<(Check, Status)> {
    let mut ended = Vec::new();
    let shared = Some(ci);
    let assigned = |check: &&Check| {
        ci.shard
            .as_ref()
            .is_none_or(|shard| shard.items().any(|(_, item)| check.holds(item)))
    };
    let missing = |name: &str| missing.iter().find(|(check, _)| *check == name).map(|(_, why)| *why);
    let executes = |name: &str| !matches!(name, "fmt" | "supply-chain" | "export") && missing(name).is_none();
    let mut checks: Vec<&Check> = wanted.iter().filter(assigned).collect();
    let first = checks.iter().any(|check| executes(check.obligation))
        && checks.iter().any(|check| check.obligation == "supply-chain");
    if first {
        checks.sort_by_key(|check| check.obligation != "supply-chain");
    }
    let mut refused = false;
    for check in checks {
        let (name, context) = (check.obligation, check.context.as_ref());
        if refused && executes(name) {
            ended.push((
                check.clone(),
                Status::Missing("the required supply-chain check did not pass".to_owned()),
            ));
            continue;
        }
        let io = (&mut *stdout, &mut *stderr);
        let started = Instant::now();
        let environment = Environment {
            check: Some(name),
            ..environment
        };
        let ran = match name {
            _ if let Some(why) = missing(name) => Err(why.to_owned()),
            "check" | "doc" => {
                let requests = match name {
                    "check" => each_crate(parsed, fuzzed),
                    _ => docs(parsed).map(|docs| vec![docs]),
                };
                let required = async |requests| {
                    rt::boxed(|| plan::required(runtime, (parsed, ci), requests, format, environment, io)).await
                };
                Ok(match requests {
                    Ok(requests) => required(requests).await,
                    Err(failed) => Err(failed),
                })
            }
            "test" => Ok(match &ci.bundle {
                Some(bundled) => {
                    let bundled = bundled.only(ci.selected("test", None).as_deref());
                    rt::boxed(|| plan::unbundled(runtime, (parsed, ci), &bundled, format, environment, io)).await
                }
                None => {
                    let tests = (&within(parsed, context), Some((ci, context)));
                    rt::boxed(|| plan::test(runtime, tests, Class::Shared, format, environment, io)).await
                }
            }),
            "fuzz" => {
                let fuzz = (&worded(parsed, FUZZ), Some((ci, None)));
                Ok(rt::boxed(|| plan::test(runtime, fuzz, Class::Shared, format, environment, io)).await)
            }
            "features" | "targets" | "msrv" => {
                let set = match name {
                    "features" => Set::Policy,
                    "targets" => Set::Targets,
                    _ => Set::Msrv,
                };
                Ok(rt::boxed(|| plan::contexts(runtime, (parsed, shared), set, format, environment, io)).await)
            }
            "fmt" => Ok(rt::boxed(|| fmt::fmt(runtime, (parsed, shared), true, format, environment, io)).await),
            "export" => match rt::boxed(|| export::check(runtime, (parsed, shared), format, environment, io)).await {
                // Git tracks no path of the export, so the obligation does not apply.
                Ok(Checked::Files(files)) if files.is_empty() => continue,
                Ok(Checked::Files(_)) => Ok(Ok(())),
                Ok(Checked::Unlisted(why)) => Err(export::unlisted(&why)),
                Err(failed) => Ok(Err(failed)),
            },
            "supply-chain" => rt::boxed(|| supply(runtime, parsed, ci, format, environment, io)).await,
            _ => Err(format!("unknown CI check `{name}`")),
        };
        let status = match ran {
            Ok(Ok(())) => Status::Passed,
            Ok(Err((errors, _))) => {
                if format == Format::Human {
                    super::term::outcome(stderr, &check.name(), "failed", started.elapsed(), "");
                }
                for mut error in errors {
                    if let Some(context) = context {
                        error = error.note(format!("in context `{}`", context.label()));
                    }
                    let error = if ci.shard.is_some() {
                        implies(error, command)
                    } else {
                        error
                    };
                    super::report(stderr, stdout, &error, format, environment);
                }
                Status::Failed
            }
            Err(reason) => {
                if format == Format::Human {
                    super::term::outcome(stderr, name, "missing", started.elapsed(), "");
                }
                Status::Missing(reason)
            }
        };
        if format == Format::Human {
            super::written(stdout, stderr);
        }
        if let Some(shard) = &ci.shard {
            shard.command(name, status == Status::Passed);
        }
        if name == "supply-chain" {
            refused = status != Status::Passed;
        }
        ended.push((check.clone(), status));
    }
    // Retain the manifest table order in summaries and shard records.
    if first {
        ended.sort_unstable_by_key(|(check, _)| wanted.iter().position(|known| known == check));
    }
    ended
}

/// Checks dependencies without compiling or writing project files.
pub(super) async fn audit(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let started = Instant::now();
    let inputs = inputs(parsed)?;
    let request = Request {
        locked: true,
        ..inputs.request()
    };
    let refresh = parsed.flag("refresh");
    let file = parsed.value("file");
    let binary = parsed.value("binary");
    let publish = parsed.value("publish-advisories");
    let verifier = parsed.value("advisory-verifier");
    let reviewer = parsed.value("review-verifier");
    let sign = parsed.value("sign-review");
    let issuer = parsed.value("link-verifier");
    let receipt = parsed.value("link-receipt");
    let signing = parsed.value("sign-link");
    if (receipt.is_some() || signing.is_some())
        && (binary.is_none() || signing.is_some() && (receipt.is_some() || refresh || parsed.flag("deny-exit-code")))
    {
        return Err(fail(
            Diagnostic::error("SR0005", "use one link operation with `--binary`"),
            EXIT_USAGE,
        ));
    }
    let jobs = [publish, verifier, reviewer, sign, issuer]
        .into_iter()
        .flatten()
        .count();
    if jobs > 1 || jobs == 1 && (file.is_some() || binary.is_some() || refresh || parsed.flag("deny-exit-code")) {
        return Err(fail(
            Diagnostic::error("SR0005", "run each signing or verifier job separately from an audit"),
            EXIT_USAGE,
        ));
    }
    let output = if let Some(publisher) = verifier {
        Some((
            "advisory-verifier",
            "verifier",
            crate::source::advisory::verifier(publisher),
        ))
    } else if let Some(publisher) = issuer {
        Some(("link-verifier", "verifier", ci::supply::shipped::verifier(publisher)))
    } else if let Some(auditor) = reviewer {
        Some(("review-verifier", "verifier", ci::supply::review::verifier(auditor)))
    } else {
        sign.map(|body| {
            (
                "signed-review",
                "note",
                ci::supply::review::sign(std::path::Path::new(body)),
            )
        })
    };
    if let Some((kind, field, result)) = output {
        let value = result.map_err(|e| fail(e, EXIT_FAILED))?;
        match format {
            Format::Human => writeln!(stdout, "{}", value.trim_end()).unwrap_or_default(),
            Format::Json => super::emit(stdout, records::text(kind, field, &value).as_bytes()),
        }
        return Ok(());
    }
    if let Some(body) = publish {
        let count = ci::supply::publish(runtime, &request, std::path::Path::new(body))
            .await
            .map_err(|e| (e, EXIT_FAILED))?;
        match format {
            Format::Human => {
                writeln!(stderr, "Published a signed advisory set with {count} sources").unwrap_or_default()
            }
            Format::Json => super::emit(
                stdout,
                records::published("advisories-published", "sources", count).as_bytes(),
            ),
        }
        return Ok(());
    }
    if file.is_some() && binary.is_some() {
        return Err(fail(
            Diagnostic::error("SR0005", "select either `--file` or `--binary`"),
            EXIT_USAGE,
        ));
    }
    let report = if let (Some(path), Some(note)) = (binary, receipt.or(signing)) {
        let binary = std::path::Path::new(path);
        let note = std::path::Path::new(note);
        if signing.is_some() {
            let count = ci::supply::shipped::sign(runtime, &request, binary, note)
                .await
                .map_err(|e| (e, EXIT_FAILED))?;
            match format {
                Format::Human => {
                    writeln!(stderr, "Signed a release receipt for {count} link inputs").unwrap_or_default()
                }
                Format::Json => super::emit(stdout, records::published("link-published", "inputs", count).as_bytes()),
            }
            return Ok(());
        }
        let answer = ci::supply::shipped::audit(runtime, &request, binary, note, refresh).await;
        super::reports(&answer.warnings, format, environment, (stdout, stderr));
        answer.result.map_err(|errors| (errors, EXIT_FAILED))?
    } else if let Some(path) = file.or(binary) {
        let (packages, graph) = if binary.is_some() {
            let bytes = file_bytes(path, "binary")?;
            let packages = crate::format::auditable::read(&bytes).ok_or_else(|| {
                fail(
                    Diagnostic::error(
                        "SR6021",
                        format!("incomplete inventory in `{path}`: missing, invalid or oversized cargo-auditable data"),
                    )
                    .help("supply an ELF64, Mach-O 64 or PE binary up to 64 MiB with at most 8 MiB of inventory JSON"),
                    EXIT_FAILED,
                )
            })?;
            let digest = crate::digest::Sha256::of(&bytes);
            let warning = Diagnostic::warning(
                "SR6021",
                format!(
                    "incomplete coverage for `{path}` ({digest}): only crates.io packages from the embedded inventory"
                ),
            )
            .help("verify provenance separately against a signed artifact digest");
            super::report(stderr, stdout, &warning, format, environment);
            (packages.packages, Some((packages.root, packages.dependencies)))
        } else {
            let bytes = file_bytes(path, "Cargo lockfile")?;
            if bytes.len() > plans::BYTES {
                return Err(fail(
                    Diagnostic::error("SR6007", "the Cargo lockfile exceeds 64 MiB"),
                    EXIT_FAILED,
                ));
            }
            let packages = crate::format::lock::cargo::read(&bytes).map_err(|e| {
                fail(
                    Diagnostic::error("SR6007", format!("cannot check Cargo.lock: {}", e.message)),
                    EXIT_FAILED,
                )
            })?;
            (packages, None)
        };
        ci::supply::audit_packages(runtime, &request, &packages, graph, refresh)
            .await
            .map_err(|errors| (errors, EXIT_FAILED))?
    } else {
        let answer = ci::supply::audit(runtime, &request, refresh).await;
        super::reports(&answer.warnings, format, environment, (stdout, stderr));
        answer
            .result
            .map_err(|errors| (errors, EXIT_FAILED))?
            .map_err(|error| (vec![error], EXIT_FAILED))?
    };
    supply_report(&report, format, environment, (stdout, stderr));
    if format == Format::Human {
        let label = if report.release.is_some() {
            "shipped package"
        } else if file.or(binary).is_some() {
            "registry package"
        } else {
            "package"
        };
        let status = if report.findings.is_empty() { "passed" } else { "failed" };
        let detail = format!(
            "{} · {} · RustSec {}",
            super::term::count(report.packages, label),
            report.scope,
            report.snapshot
        );
        super::term::outcome(stderr, "audit", status, started.elapsed(), &detail);
    }
    if report.findings.is_empty() {
        Ok(())
    } else {
        let code = if parsed.flag("deny-exit-code") {
            report.deny_exit
        } else {
            EXIT_FAILED
        };
        Err((report.findings, code))
    }
}

fn supply_report(
    report: &ci::supply::Report,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) {
    super::reports(&report.warnings, format, environment, (stdout, stderr));
    if format == Format::Json {
        let mut row = crate::format::json::Writer::new();
        row.object_start();
        row.key("type");
        row.string("supply-chain");
        row.key("snapshot");
        row.string(report.snapshot.hex().digits(64));
        if let Some(team) = &report.team {
            row.key("signed_advisories");
            row.string(team);
        }
        if let Some((artifact, count)) = report.release {
            row.key("artifact");
            row.string(artifact.hex().digits(64));
            row.key("link_inputs");
            row.u64(count as u64);
        }
        if !report.reviews.is_empty() {
            row.key("signed_reviews");
            row.array_start();
            for review in &report.reviews {
                row.object_start();
                for (key, hash) in ["archive", "note", "evidence"].into_iter().zip(review) {
                    row.key(key);
                    row.string(hash.hex().digits(64));
                }
                row.object_end();
            }
            row.array_end();
        }
        for (key, value) in [
            ("packages", report.packages as u64),
            ("stored_bytes", report.bytes as u64),
            (
                "acquisition_us",
                u64::try_from(report.waited.as_micros()).unwrap_or(u64::MAX),
            ),
            ("parse_us", u64::try_from(report.parsed.as_micros()).unwrap_or(u64::MAX)),
            (
                "check_us",
                u64::try_from(report.checked.as_micros()).unwrap_or(u64::MAX),
            ),
        ] {
            row.key(key);
            row.u64(value);
        }
        row.object_end();
        super::emit_line(stdout, format_args!("{}", row.finish()));
    }
}

/// Runs the supply-chain check of the plan. A missing snapshot is a distinct CI status.
async fn supply(
    runtime: &rt::Context,
    parsed: &Parsed,
    ci: &Ci,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<Result<(), Failed>, String> {
    let inputs = match inputs(parsed) {
        Ok(inputs) => inputs,
        Err(errors) => return Ok(Err(errors)),
    };
    let wanted = match plan::request(parsed, Mode::Check) {
        Ok(wanted) => wanted,
        Err(errors) => return Ok(Err(errors)),
    };
    let request = Request {
        locked: parsed.flag("locked"),
        held: Some(&ci.held),
        ..inputs.request()
    };
    let answer = ci::supply::run(runtime, &request, &wanted).await;
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    let report = match answer.result {
        Err(errors) => return Ok(Err((errors, EXIT_FAILED))),
        Ok(Err(reason)) => {
            let message = reason.message.clone();
            super::report(stderr, stdout, &reason, format, environment);
            return Err(message);
        }
        Ok(Ok(report)) => report,
    };
    supply_report(&report, format, environment, (stdout, stderr));
    Ok(if report.findings.is_empty() {
        Ok(())
    } else {
        Err((report.findings, EXIT_FAILED))
    })
}

/// `parsed` with `words` before `--`, the words of the command of an obligation.
fn worded(parsed: &Parsed, words: &str) -> Parsed {
    Parsed {
        args: vec![words.to_owned()],
        ..parsed.clone()
    }
}

/// `parsed` with the package, the target and the features of `context`, as the command line of `sr test` or `sr check`
/// gives them.
pub(super) fn within(parsed: &Parsed, context: Option<&crate::plan::Context>) -> Parsed {
    let mut parsed = parsed.clone();
    if let Some(context) = context {
        let [package, target, features, all, bare] = &super::surface::CONTEXT;
        let (request, named) = (&context.request, context.features());
        let options = [
            (package, true, Some(request.packages[0].clone())),
            (target, request.target.is_some(), request.target.clone()),
            (all, request.all_features, None),
            (bare, !request.all_features && !request.default_features, None),
            (features, !named.is_empty(), Some(named.join(","))),
        ];
        let given = options.into_iter().filter(|(_, given, _)| *given);
        parsed.options.extend(given.map(|(option, _, value)| (option, value)));
    }
    parsed
}

/// SR4032 for the declared feature contexts `contexts`, in which no check runs the tests.
fn untested(contexts: &[crate::plan::Context]) -> Option<Diagnostic> {
    let labels: Vec<String> = (contexts.iter())
        .map(|context| format!("`{}`", context.label()))
        .collect();
    let count = super::term::count(labels.len(), "feature context");
    (!labels.is_empty()).then(|| {
        Diagnostic::warning("SR4032", format!("no test runs in {count}"))
            .note(labels.join(", "))
            .help("name each context whose tests must run in `test-features` of the `[policy]` of its package")
    })
}

/// SR4038 for what the project declares and no check of `required` covers: its targets, but for the target of each check
/// that names none, then its fuzz crates.
fn uncovered(declared: &ci::Declared, required: &[&str]) -> impl Iterator<Item = Diagnostic> {
    let runs = |checks: &[&str]| checks.iter().any(|check| required.contains(check));
    let here = declared.here.as_ref().filter(|_| runs(&["check", "test", "features"]));
    let targets = (declared.targets.iter()).filter(|target| !runs(&["targets"]) && here != Some(target));
    let fuzz = (declared.fuzz.iter()).filter(|_| !runs(&["check", "fuzz"]));
    let warning = |names: Vec<String>, noun, help| {
        (!names.is_empty()).then(|| {
            let count = super::term::count(names.len(), noun);
            Diagnostic::warning("SR4038", format!("no required check covers {count}"))
                .note(names.join(", "))
                .help(help)
        })
    };
    let quoted = |name: &String| format!("`{name}`");
    [
        warning(
            targets.map(quoted).collect(),
            "target",
            "add `targets` to `[policy] required`, or remove the target from `[toolchain] targets`",
        ),
        warning(
            fuzz.map(quoted).collect(),
            "fuzz crate",
            "add `check` or `fuzz` to `[policy] required`",
        ),
    ]
    .into_iter()
    .flatten()
}

/// `parsed` with `--locked`, which `--plan` and `--partition` imply, and `sr export --check`.
pub(super) fn locked(parsed: &Parsed) -> Parsed {
    let mut parsed = parsed.clone();
    parsed.options.push((&super::surface::LOCKED, None));
    parsed
}

/// `error`, with a note on an SR6008 that says why `--locked` holds for the plans and the shards of `command`.
fn implies(error: Diagnostic, command: &str) -> Diagnostic {
    match error.code {
        "SR6008" => error.note(format!(
            "`{command} --plan` and `{command} --partition` imply `--locked`, so each shard runs the lock of the plan"
        )),
        _ => error,
    }
}

/// Whether `parsed` plans or runs a shard of the obligation of its command.
pub(super) fn sharded(parsed: &Parsed) -> bool {
    (parsed.options.iter()).any(|(opt, _)| SHARDED.contains(&opt.long))
}

/// SR0005 when `parsed` holds words or an option of a run, which a plan fixes for each of its shards.
fn fixed(parsed: &Parsed, command: &str) -> Result<(), Failed> {
    let given = match parsed.args.first() {
        Some(_) => Some("words".to_owned()),
        None => (parsed.options.iter())
            .find(|(opt, _)| FIXED.contains(&opt.long))
            .map(|(opt, _)| format!("`--{}`", opt.long)),
    };
    let Some(given) = given else { return Ok(()) };
    let planned = (parsed.options.iter()).find_map(|(opt, _)| PLANNED.iter().find(|long| **long == opt.long));
    let error = Diagnostic::error(
        "SR0005",
        format!("`{command} --{}` takes no {given}", planned.unwrap_or(&"plan")),
    )
    .help("the plan fixes the tests of each shard, so give them to no shard");
    Err(fail(error, EXIT_USAGE))
}

/// The command that plans and runs the shards of `only`: `sr ci` for the policy of the project, or the
/// command of that one obligation.
fn command(only: Option<&str>) -> String {
    format!("{} {}", crate::PROGRAM, only.unwrap_or("ci"))
}

/// The plan of the obligations `wanted` of the policy `policy` on at most `shards` shards. With
/// `bundling`, the items of `test` hold no test that compiles when it runs. Each item that
/// `recorded` weighs takes that weight. With the plan comes the SR4022 warning of each root that it gives no item. Then
/// how each obligation ended in it: `Missing` with the reason when it is one of `missing` or subrosa cannot check it,
/// else `Passed`. A `Passed` obligation has no item when the check of each of its contexts leaves out each root. `export` is in the plan only
/// when git tracks a path of the export, as one item.
async fn planned(
    runtime: &rt::Context,
    (parsed, request, bundling): (&Parsed, &Request<'_>, bool),
    (wanted, missing, fuzzed): (&[Check], &[Missing], bool),
    (policy, shards, recorded): (&[String], u32, &FastMap<B3, u64>),
) -> Result<((Plan, Vec<Diagnostic>), Vec<(Check, Status)>), Failed> {
    let (mut requests, mut single, mut ended) = (Vec::new(), Vec::new(), Vec::new());
    for check in wanted {
        let name = check.obligation;
        let status = match name {
            _ if let Some((_, why)) = missing.iter().find(|(check, _)| *check == name) => {
                Status::Missing((*why).to_owned())
            }
            "check" => {
                let checks = each_crate(parsed, fuzzed)?.into_iter();
                requests.extend(checks.map(|request| wanted_of("check", None, request, Mode::Check)));
                Status::Passed
            }
            "test" => {
                let parsed = &within(parsed, check.context.as_ref());
                let request = plan::tests(parsed, Class::Shared)?;
                let selector = match bundling {
                    true => plan::selector(&worded(parsed, COMPILED))?,
                    false => None,
                };
                requests.push(Wanted {
                    selector,
                    ..wanted_of("test", check.context.clone(), request, Mode::Build)
                });
                Status::Passed
            }
            // The items of `fuzz` are the roots that the words of its command take.
            "fuzz" => {
                let words = worded(parsed, FUZZ);
                let request = plan::tests(&words, Class::Shared)?;
                requests.push(Wanted {
                    selector: plan::selector(&words)?,
                    ..wanted_of("fuzz", None, request, Mode::Build)
                });
                Status::Passed
            }
            "features" | "targets" | "msrv" => {
                let derive: query::Derive = match name {
                    "features" => crate::plan::contexts,
                    "targets" => crate::plan::targets,
                    _ => crate::plan::minimums,
                };
                for context in contexts(runtime, (parsed, request), derive).await? {
                    let mut wanted = wanted_of(name, None, context.request.clone(), Mode::Check);
                    wanted.whole = name == "features";
                    wanted.context = Some(context);
                    requests.push(wanted);
                }
                Status::Passed
            }
            // The pages of the crates link one another, so one shard builds them all.
            "doc" | "fmt" | "supply-chain" => {
                single.push(name);
                Status::Passed
            }
            // A plan binds the source, so each shard sees the paths that git tracks here.
            "export" => match crate::ops::export::check(runtime, request).await.result {
                Ok((Checked::Files(files), ..)) if files.is_empty() => continue,
                Ok((Checked::Files(_), ..)) => {
                    single.push("export");
                    Status::Passed
                }
                Ok((Checked::Unlisted(why), ..)) => Status::Missing(export::unlisted(&why)),
                Err(errors) => return Err((errors, EXIT_FAILED)),
            },
            _ => Status::Missing(format!("unknown CI check `{name}`")),
        };
        ended.push((check.clone(), status));
    }
    let obligations = (ended.iter())
        .map(|(check, status)| (check.name(), *status == Status::Passed))
        .collect();
    let answer = ci::plan(
        runtime,
        request,
        (&requests, &single),
        (policy, obligations, shards),
        recorded,
    )
    .await;
    let planned = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    Ok((planned, ended))
}

/// One request of the obligation `obligation`, as one item for each of its roots.
fn wanted_of(
    obligation: &'static str,
    context: Option<crate::plan::Context>,
    request: crate::plan::Request,
    mode: Mode,
) -> Wanted {
    Wanted {
        obligation,
        whole: false,
        context,
        request,
        selector: None,
        mode,
    }
}

/// The contexts that `derive` gives of the members of the project, as `sr check --all-contexts` or `sr check --msrv`
/// derives them, in the session of `sr ci`.
async fn contexts(
    runtime: &rt::Context,
    (parsed, request): (&Parsed, &Request<'_>),
    derive: query::Derive,
) -> Result<Vec<crate::plan::Context>, Failed> {
    let wanted = plan::request(parsed, Mode::Check)?;
    let contexts = match query::contexts(runtime, request, (&wanted, derive), false).await {
        Ok(contexts) => contexts,
        Err(answer) => return Err((answer.result.err().unwrap_or_default(), EXIT_FAILED)),
    };
    let derived = contexts.contexts.clone();
    let closed = contexts.close(runtime, request).await;
    closed.result.map(|()| derived).map_err(|errors| (errors, EXIT_FAILED))
}

/// SR5036 when `plan` binds another commit of `HEAD`, another worktree, another build toolchain, or a policy other than
/// `policy`, than this checkout: the results of the shard would not count for the plan. The plan of a bundle binds the
/// toolchain of the host that built it, and this host runs no compile, so this host checks its source alone.
async fn bound(
    runtime: &rt::Context,
    request: &Request<'_>,
    (plan, policy, bundled): (&Plan, &[String], bool),
    command: &str,
) -> Result<(), Failed> {
    let here = match bundled {
        // A host of another target can still start the tests, through the runner of the target. If not, that is SR5085.
        true => {
            let source = ci::sourced(runtime, request).await.result;
            let (head, overlay, paths) = source.map_err(|errors| (errors, EXIT_FAILED))?;
            ci::Bound {
                head,
                overlay,
                toolchain: plan.toolchain,
                paths,
            }
        }
        false => (ci::bound(runtime, request).await.result).map_err(|errors| (errors, EXIT_FAILED))?,
    };
    let changed = here.paths;
    let differs = [
        ("commit of `HEAD`", plan.head.clone(), here.head),
        ("worktree", plan.overlay.to_string(), here.overlay.to_string()),
        (
            "build toolchain",
            plan.toolchain.to_string(),
            here.toolchain.to_string(),
        ),
        ("policy", plan.policy.join(", "), policy.join(", ")),
    ];
    let Some((input, planned, here)) = differs.into_iter().find(|(_, planned, here)| planned != here) else {
        return Ok(());
    };
    let message = format!("the plan names another {input}: `{planned}`, and this checkout has `{here}`");
    let help = match (command == self::command(None), input) {
        (false, "policy") => format!("plan with `{command} --plan`, or run the shard with `sr ci --partition`"),
        _ => "plan again, or run each shard on the commit, the toolchain, and the policy of its plan".to_owned(),
    };
    let mut error = Diagnostic::error("SR5036", message).help(help);
    // An untracked file, such as a plan file in the worktree, changes the overlay.
    if input == "worktree" {
        let paths: Vec<String> = changed.iter().take(10).map(|path| format!("`{path}`")).collect();
        let more = match changed.len() - paths.len() {
            0 => String::new(),
            more => format!(", and {more} more"),
        };
        error = error.note(match paths.is_empty() {
            true => "this checkout does not differ from `HEAD`".to_owned(),
            false => format!("this checkout differs from `HEAD` at {}{more}", paths.join(", ")),
        });
    }
    Err((vec![error], EXIT_FAILED))
}

/// `sr test` of the command line. When this host has no runner for the target (SR5085), it also bundles the tests into
/// a file of the output directory, for a host that can run them. The error names that file, or why there is none, such
/// as an option that `--bundle` does not take.
pub(super) async fn test(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let what = (parsed, None);
    let ran = plan::test(runtime, what, Class::Shared, format, environment, (stdout, stderr)).await;
    let Err((mut errors, code)) = ran else { return ran };
    if let Some(error) = errors.iter_mut().find(|error| error.code == "SR5085") {
        let mut engine = Engine::new(runtime, Variables::of_process());
        let bundled = match crate::project::find(runtime, &mut engine, Path::new(".")).await {
            Ok(root) => {
                let file = root.out().join("tests.tar").display().to_string();
                let mut parsed = parsed.clone();
                parsed.options.push((&super::surface::BUNDLE, Some(file.clone())));
                let environment = Environment {
                    github: None,
                    ..environment
                };
                let io = (&mut std::io::sink(), &mut String::new());
                let written = rt::boxed(|| ci(runtime, (&parsed, Some("test")), Format::Human, environment, io)).await;
                written.map(|()| file)
            }
            Err(errors) => Err((errors, EXIT_FAILED)),
        };
        match bundled {
            Ok(file) => error.help.push(format!(
                "or run them on a host that can, in the same checkout: `{} test --run-bundle {file}`",
                crate::PROGRAM
            )),
            Err((refused, _)) => {
                (error.notes)
                    .extend((refused.iter()).map(|refused| format!("no bundle holds them: {}", refused.message)));
            }
        }
    }
    Err((errors, code))
}

/// The file of `--bundle`, or `None` with no `--bundle`. SR0005 with an option of
/// [`UNBUNDLED`].
fn bundle(parsed: &Parsed) -> Result<Option<String>, Failed> {
    let Some(file) = parsed.value("bundle") else {
        return Ok(None);
    };
    if let Some((opt, _)) = parsed.options.iter().find(|(opt, _)| UNBUNDLED.contains(&opt.long)) {
        let message = format!(
            "`--bundle` writes a plan and the files of its tests, and takes no `--{}`",
            opt.long
        );
        let mut error = Diagnostic::error("SR0005", message);
        if !UNRUN.contains(&opt.long) {
            error = error.help("run the shards of the bundle with `sr test --run-bundle` on a host of its target");
        }
        return Err(fail(error, EXIT_USAGE));
    }
    Ok(Some(file.to_owned()))
}

/// Builds the tests of the items of `plan` for `sr test --bundle` in the session of `ci`, and writes the bundle to
/// `file`: the manifest, then each file. SR5055 warns of the tests that it leaves out. SR0018
/// for each run unit that needs what no other host holds refuses the bundle, so no file is written. SR5002 is a file of
/// the store that does not read, and SR5044 is a bundle that subrosa cannot write.
async fn bundled(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, &Ci),
    (file, plan): (&str, &Plan),
    (format, environment): (Format, Environment),
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let roots = (plan.items.iter())
        .filter_map(|item| Some(item.unit.as_ref()?.id))
        .collect();
    let io = (&mut *stdout, &mut *stderr);
    let built = plan::bundle(runtime, (parsed, ci), roots, format, environment, io).await?;
    let (errors, warnings): (Vec<Diagnostic>, Vec<Diagnostic>) = (built.diagnostics.into_iter())
        .partition(|diagnostic| diagnostic.severity == crate::diagnostic::Severity::Error);
    super::reports(&warnings, format, environment, (stdout, stderr));
    if !errors.is_empty() {
        return Err((errors, EXIT_FAILED));
    }
    let bundle = crate::format::bundle::Bundle {
        plan: plan.clone(),
        target: built.target,
        profile: built.profile,
        units: built.units,
    };
    let (units, files) = (bundle.units.len(), built.files.len());
    let unwritten = |error: std::io::Error| {
        let error = Diagnostic::error("SR5044", format!("cannot write the bundle `{file}`: {error}"))
            .help("give `--bundle` a file in a directory that subrosa can write, outside the worktree");
        (vec![error], EXIT_FAILED)
    };
    let out = std::fs::File::create(file).map_err(unwritten)?;
    let written = crate::exec::write(&bundle, built.files, std::io::BufWriter::new(out));
    written.map_err(|(unread, error)| match unread {
        Some(path) => {
            let message = format!("the store failed: cannot read `{}`: {error}", path.display());
            (vec![Diagnostic::error("SR5002", message)], EXIT_FAILED)
        }
        None => unwritten(error),
    })?;
    let bytes = std::fs::metadata(file).map_err(unwritten)?.len();
    if format == Format::Human {
        writeln!(
            stderr,
            "Bundled {} and {} into `{file}` · {} bytes",
            super::term::count(units, "run unit"),
            super::term::count(files, "file"),
            bytes
        )
        .unwrap_or_default();
    }
    Ok(())
}

/// The value of `--shards`, which only `--plan` takes: at least 1, and 1 when it is absent.
fn shards(parsed: &Parsed, planning: bool) -> Result<u32, Failed> {
    let Some(value) = parsed.value("shards") else {
        return Ok(1);
    };
    if !planning {
        let error = Diagnostic::error("SR0005", "`--shards` gives the shards of a plan").help("add `--plan`");
        return Err(fail(error, EXIT_USAGE));
    }
    match value.parse::<u32>() {
        Ok(shards) if shards > 0 => Ok(shards),
        _ => {
            let error = Diagnostic::error("SR0004", format!("`{value}` is not a valid value for `--shards`"))
                .help("give a count of 1 or more");
            Err(fail(error, EXIT_USAGE))
        }
    }
}

/// The weight of each item that the shard records of `--weights` give, which only `--plan` takes:
/// the recorded microseconds of its work, from the last record that gives it. An item whose work did not end
/// gives none. SR0005 with no `--plan`, and a warning SR5043 for each record that gives no weight: a file that does not
/// read, or a record that is not intact. A plan with no record weighs its items as before.
fn weights(parsed: &Parsed, planning: bool, command: &str) -> Result<(FastMap<B3, u64>, Vec<Diagnostic>), Failed> {
    let (mut weights, mut warnings) = (FastMap::default(), Vec::new());
    for file in parsed.values("weights") {
        if !planning {
            let error = Diagnostic::error("SR0005", "`--weights` weighs the items of a plan").help("add `--plan`");
            return Err(fail(error, EXIT_USAGE));
        }
        let read = bounded(file).map_err(|error| error.to_string());
        match read.and_then(|bytes| plans::record(&bytes)) {
            Ok(record) => {
                for ended in (record.ends.iter()).filter(|ended| ended.status != "cancelled" && ended.weight > 0) {
                    weights.insert(ended.item, ended.weight);
                }
            }
            Err(why) => warnings.push(
                Diagnostic::warning("SR5043", format!("the shard record `{file}` gives no weights: {why}")).help(
                    format!("give `--weights` the shard records of an earlier run of `{command} --partition`"),
                ),
            ),
        }
    }
    Ok((weights, warnings))
}

/// The shard of `--partition <k>/<n>` of the plan in the file of `--plan-file`, or of the plan `bundled` of the bundle
/// of `--run-bundle`, with the file of `--record`, or `None` with no partition. `n` is the count of the shards of CI, at
/// least that of the plan. Shard `k` above the shard count of the plan holds no item, so a CI with a fixed count of jobs
/// passes. SR0006 for `--partition` or `--plan-file` alone, SR0005 with `--plan` or for `--record` alone, SR0004 for a
/// value that is not `<k>/<n>` with `k` from 1 to `n`, or for `n` below the shard count of the plan, and SR0012, SR5035,
/// or SR5036 for a plan file that does not read.
fn shard(parsed: &Parsed, (planning, command): (bool, &str), bundled: Option<&Plan>) -> Result<Option<Shard>, Failed> {
    let usage = |error: Diagnostic| Err(fail(error, EXIT_USAGE));
    let record = parsed.value("record").map(str::to_owned);
    let (partition, plan) = match (parsed.value("partition"), parsed.value("plan-file")) {
        (None, None) if record.is_some() => {
            return usage(
                Diagnostic::error("SR0005", "`--record` writes the record of a shard")
                    .help("run a shard with `--partition <k>/<n>` and `--plan-file`"),
            );
        }
        (None, None) => return Ok(None),
        (Some(partition), None) if let Some(plan) = bundled => (partition, plan.clone()),
        (Some(_), None) => {
            return usage(
                Diagnostic::error("SR0006", "`--partition` runs a shard of a plan file").help(format!(
                    "give the output of `{command} --plan --format json` with `--plan-file`"
                )),
            );
        }
        (None, Some(_)) => {
            return usage(
                Diagnostic::error("SR0006", "`--plan-file` gives the plan of `--partition`")
                    .help("give the shard to run with `--partition <k>/<n>`"),
            );
        }
        (Some(_), Some(_)) if planning => {
            return usage(
                Diagnostic::error("SR0005", "`--plan` prints a plan, and `--partition` runs one")
                    .help("give one of them"),
            );
        }
        (Some(partition), Some(file)) => (partition, plan_file(file, command)?),
    };
    let invalid = |help: String| {
        let error = Diagnostic::error(
            "SR0004",
            format!("`{partition}` is not a valid value for `--partition`"),
        );
        Err(fail(error.help(help), EXIT_USAGE))
    };
    let parts = (partition.split_once('/')).and_then(|(k, n)| Some((k.parse::<u32>().ok()?, n.parse::<u32>().ok()?)));
    let Some((number, shards)) = parts.filter(|&(k, n)| k >= 1 && k <= n) else {
        return invalid("write `--partition <k>/<n>`, with `k` from 1 to `n`".to_owned());
    };
    if shards < plan.shards {
        return invalid(format!(
            "the plan holds {}, so write `--partition <k>/<n>` with `n` of at least {}",
            super::term::count(plan.shards as usize, "shard"),
            plan.shards
        ));
    }
    let ended = RefCell::new(vec![None; plan.items.len()]);
    let record = record.map(|file| (file, RefCell::default()));
    Ok(Some(Shard {
        plan,
        number,
        host: bundled.and_then(|_| crate::toolchain::host()),
        ended,
        record,
    }))
}

/// The plan in the file `file`. SR0012 for a file that does not read, SR5035 for a plan that is not intact, and SR5036
/// for a plan of another release of subrosa: a plan, its shards, and `sr ci verify` run one release.
fn plan_file(file: &str, command: &str) -> Result<Plan, Failed> {
    let plan = plans::read(&file_bytes(file, "plan file")?).map_err(|why| {
        let error = Diagnostic::error("SR5035", format!("the plan file `{file}` is not intact: {why}")).help(format!(
            "give each shard the file of one `{command} --plan --format json`"
        ));
        (vec![error], EXIT_FAILED)
    })?;
    released(plan, ("plan file", file))
}

/// `plan`, the plan of the `what` in the file `file`, when this release of subrosa wrote it. Else SR5036: a plan, its
/// shards, and `sr ci verify` run one release.
fn released(plan: Plan, (what, file): (&str, &str)) -> Result<Plan, Failed> {
    if plan.subrosa != crate::VERSION {
        let message = format!(
            "the {what} `{file}` is of subrosa {}, and this is subrosa {}",
            plan.subrosa,
            crate::VERSION
        );
        let error = Diagnostic::error("SR5036", message)
            .help("plan, run each shard, and verify the shard records with one release of subrosa");
        return Err((vec![error], EXIT_FAILED));
    }
    Ok(plan)
}

/// The file of `--run-bundle` and its bundle, or `None` with no `--run-bundle`. SR0005 with
/// an option of [`UNRUN`], SR0012 for a file that does not read, SR5054 for a bundle that is not intact, and SR5036 for a
/// bundle of another release of subrosa.
fn unbundled(parsed: &Parsed) -> Result<Option<crate::exec::Runnable>, Failed> {
    let Some(file) = parsed.value("run-bundle") else {
        return Ok(None);
    };
    if let Some((opt, _)) = parsed.options.iter().find(|(opt, _)| UNRUN.contains(&opt.long)) {
        let message = format!(
            "`--run-bundle` runs the tests that its bundle built, and takes no `--{}`",
            opt.long
        );
        let mut error = Diagnostic::error("SR0005", message);
        if !UNBUNDLED.contains(&opt.long) {
            error = error.help("give that option to `sr test --bundle`");
        }
        return Err(fail(error, EXIT_USAGE));
    }
    let mut runnable = runnable(file)?;
    runnable.bundle.plan = released(runnable.bundle.plan, ("bundle", file))?;
    Ok(Some(runnable))
}

/// The bundle in the file `file`, read up to the end of its manifest. SR0012 for a file that does not read, and SR5054
/// for a bundle that is not intact.
fn runnable(file: &str) -> Result<crate::exec::Runnable, Failed> {
    let mut opened = std::fs::File::open(file).map_err(|error| {
        let error = Diagnostic::error("SR0012", format!("cannot read the bundle `{file}`: {error}"));
        (vec![error], EXIT_FAILED)
    })?;
    crate::exec::Runnable::read(file.into(), &mut opened)
        .map_err(|why| (vec![crate::exec::not_intact(file.as_ref(), &why)], EXIT_FAILED))
}

/// The plan of the plan file or of the bundle `file`, with the target of a bundle. SR0012 for a
/// file that does not read, SR5035 or SR5054 for one that is not intact, and SR5036 for one of another release of
/// subrosa.
fn plan_of(file: &str) -> Result<(Plan, Option<String>), Failed> {
    let unread = |error: std::io::Error| {
        let error = Diagnostic::error("SR0012", format!("cannot read the plan file `{file}`: {error}"));
        (vec![error], EXIT_FAILED)
    };
    let mut head = Vec::new();
    let opened = std::fs::File::open(file).map_err(unread)?;
    opened.take(512).read_to_end(&mut head).map_err(unread)?;
    if !crate::format::bundle::starts(&head) {
        return Ok((plan_file(file, &command(None))?, None));
    }
    let bundle = runnable(file)?.bundle;
    Ok((released(bundle.plan, ("bundle", file))?, Some(bundle.target)))
}

/// The bytes of the file `file`, at most one byte more than [`plans::BYTES`], so that its reader refuses a larger file.
fn bounded(file: &str) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let most = u64::try_from(plans::BYTES).unwrap_or(u64::MAX).saturating_add(1);
    let read = std::fs::File::open(file).and_then(|opened| opened.take(most).read_to_end(&mut bytes));
    read.map(|_| bytes)
}

/// The [`bounded`] bytes of the `what` in the file `file`. SR0012 for a file that does not read.
fn file_bytes(file: &str, what: &str) -> Result<Vec<u8>, Failed> {
    bounded(file).map_err(|error| {
        let error = Diagnostic::error("SR0012", format!("cannot read the {what} `{file}`: {error}"));
        (vec![error], EXIT_FAILED)
    })
}

/// `sr ci verify <plan> <record>...`: the coverage of the plan by the shard records. It
/// writes the count of the assignments that verified, or with JSON the `coverage` record. In GitHub Actions, the step
/// summary also gets one row for each assignment, first each one that did not verify. SR5041 unless each assignment
/// verified and the plan file states each obligation of its policy `planned`. A record that is not intact covers
/// nothing, and a note names it. Each record of `--base` is of a run of the base commit: each row keeps the outcome
/// that it gives, and a failure that it gives too is a suspected failure of the base, which still fails.
pub(super) fn verify(
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    stdout: &mut impl Write,
) -> Result<(), Failed> {
    // The parser requires the plan file.
    let (file, files) = (&parsed.args[0], &parsed.args[1..]);
    let (plan, target) = plan_of(file)?;
    let native = parsed.flag("native");
    if native && target.is_none() {
        let error = Diagnostic::error("SR0005", "`--native` checks the hosts of the shards of a bundle")
            .help("give the bundle of `sr test --bundle` in place of the plan file");
        return Err(fail(error, EXIT_USAGE));
    }
    let (mut records, mut notes) = (Vec::new(), Vec::new());
    for file in files {
        match plans::record(&file_bytes(file, "shard record")?) {
            Ok(record) => records.push(record),
            Err(why) => notes.push(format!(
                "the shard record `{file}` is not intact, so it covers nothing: {why}"
            )),
        }
    }
    let mut base = Vec::new();
    for file in parsed.values("base") {
        match plans::record(&file_bytes(file, "shard record")?) {
            Ok(record) => base.extend(record.ends),
            Err(why) => notes.push(format!(
                "the base record `{file}` is not intact, so it gives no outcome: {why}"
            )),
        }
    }
    let (rows, missing) = ci::verify(&plan, (&records, &base), target.as_deref().filter(|_| native));
    let verified = |row: &&ci::Row| row.status == ci::Verified::Verified;
    let unverified: Vec<&ci::Row> = rows.iter().filter(|row| !verified(row)).collect();
    let line = format!(
        "{} of {} verified",
        rows.len() - unverified.len(),
        super::term::count(rows.len(), "assignment")
    );
    if let Some(github) = environment.github {
        // The table holds a bounded count of rows, so each row that did not verify comes first.
        let ordered = unverified.iter().copied().chain(rows.iter().filter(verified));
        github.coverage(
            &line,
            ordered.map(|row| {
                let item = &plan.items[row.item];
                let result = row.results.last().map_or_else(String::new, ToString::to_string);
                let status = match again(row) {
                    Some(_) => "failed, also at the base",
                    None => row.status.as_str(),
                };
                [item.shard.to_string(), work(item), status.to_owned(), result]
            }),
        );
    }
    match format {
        Format::Json => super::emit(stdout, records::verified(&plan, &rows, &missing).as_bytes()),
        Format::Human => super::emit_line(stdout, format_args!("{line}")),
    }
    if unverified.is_empty() && missing.is_empty() {
        return Ok(());
    }
    let mut error = match unverified.len() {
        0 => {
            let names: Vec<String> = missing.iter().map(|name| format!("`{name}`")).collect();
            Diagnostic::error(
                "SR5041",
                format!("the plan gives no assignment to {}", names.join(", ")),
            )
            .help("remove a check that subrosa cannot run from `[policy] required`, and plan again")
        }
        count => Diagnostic::error(
            "SR5041",
            format!(
                "{count} of {} did not verify",
                super::term::count(rows.len(), "assignment")
            ),
        )
        .help("run each shard that did not verify again, and give `sr ci verify` the record of its last run"),
    };
    for row in unverified.iter().take(10) {
        let item = &plan.items[row.item];
        let why = row.why.as_deref().unwrap_or_default();
        let status = row.status.as_str();
        let base = match again(row) {
            Some(true) => ", and it failed at the base too, with the same result keys",
            Some(false) => ", and it failed at the base too, with other result keys",
            None => "",
        };
        error = error.note(format!(
            "`{}` of shard {} is {status}: {why}{base}",
            work(item),
            item.shard
        ));
    }
    if unverified.len() > 10 {
        error = error.note(format!("{} more assignments did not verify", unverified.len() - 10));
    }
    for name in missing {
        error = error.note(format!(
            "the plan file does not state the required check `{name}` `planned`, so no shard covers it"
        ));
    }
    for note in notes {
        error = error.note(note);
    }
    Err((vec![error], EXIT_FAILED))
}

/// For a failed `row` that the records of the base fail too, whether its result keys are those of the base: a suspected
/// failure of the base. Else `None`.
fn again(row: &ci::Row) -> Option<bool> {
    let failed = |base: &&plans::ItemEnd| row.status == ci::Verified::Failed && base.status == "failed";
    Some(row.base.as_ref().filter(failed)?.results == row.results)
}

/// The work of `item` for people: its obligation, its unit as `<package>/<crate> <kind>`, with ` test` for a test
/// harness, and the package and the policy of its context.
fn work(item: &Item) -> String {
    let mut work = item.obligation.clone();
    if let Some(unit) = &item.unit {
        write!(work, " {}/{} {}", unit.package, unit.krate, unit.kind).unwrap_or_default();
        if unit.test {
            work += " test";
        }
    }
    if let Some(context) = &item.context {
        write!(work, " in {}: {}", context.package, context.policy).unwrap_or_default();
        if let Some(msrv) = &context.msrv {
            write!(work, " (msrv {msrv})").unwrap_or_default();
        }
    }
    work
}

/// Writes `plan`: its records as JSON Lines, or a line for each shard for people.
fn print(plan: &Plan, format: Format, (stdout, stderr): (&mut impl Write, &mut String)) {
    match format {
        Format::Json => super::emit(stdout, plan.lines().as_bytes()),
        Format::Human => {
            for number in 1..=plan.shards {
                let items = plan.items.iter().filter(|item| item.shard == number);
                let (count, weight) = items.fold((0, 0), |(count, weight), item| (count + 1, weight + item.weight));
                let line = format!(
                    "Shard {number} of {}: {} · weight {}\n",
                    plan.shards,
                    super::term::count(count, "item"),
                    super::term::duration(std::time::Duration::from_micros(weight))
                );
                super::emit(stdout, line.as_bytes());
            }
            writeln!(
                stderr,
                "Planned ci · {} on {}",
                super::term::count(plan.items.len(), "item"),
                super::term::count(plan.shards as usize, "shard")
            )
            .unwrap_or_default();
        }
    }
}

/// The nonzero counts of the ends of checks or items.
fn ends(counts: &[(usize, &str)]) -> String {
    counts
        .iter()
        .filter(|&&(n, _)| n > 0)
        .map(|&(n, status)| format!("{n} {status}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `item-end` record of each item of `shard`, and for people the counts of their ends. Marks each obligation of
/// `ended` failed when one of its items did not run or reuse its work.
fn covered(shard: &Shard, ended: &mut [(Check, Status)], format: Format, stderr: &mut String) -> String {
    let (mut counts, mut lines) = ([0_usize; 4], String::new());
    for (at, item) in shard.items() {
        let status = shard.status(at);
        if let Some(index) = ["ran", "reused", "failed", "cancelled"]
            .iter()
            .position(|known| *known == status)
        {
            counts[index] += 1;
        }
        if !matches!(status, "ran" | "reused")
            && let Some((_, ended)) = ended.iter_mut().find(|(check, _)| check.holds(item))
            && *ended == Status::Passed
        {
            *ended = Status::Failed;
        }
        let (keys, weight) = (shard.ended.borrow()[at].as_ref())
            .map(|(_, keys, weight)| (keys.clone(), *weight))
            .unwrap_or_default();
        lines.push_str(&plans::item_end(item, (status, weight), &keys));
    }
    if format == Format::Human {
        let [ran, reused, failed, cancelled] = counts;
        let (number, of) = (shard.number, shard.plan.shards);
        match number > of {
            true => writeln!(stderr, "shard {number} · no work"),
            false => writeln!(
                stderr,
                "shard {number}/{of} · {}",
                ends(&[
                    (ran, "ran"),
                    (reused, "reused"),
                    (failed, "failed"),
                    (cancelled, "cancelled")
                ])
            ),
        }
        .unwrap_or_default();
    }
    lines
}
