//! Run units: each program that subrosa runs to test or bench, its list and its run, and what it gave. The
//! scheduler runs them as nodes after the actions of the plan.

mod alone;
mod dispatch;
mod draft;
mod fuzz;
mod history;
mod launch;
mod list;
mod room;
use alone::{Lone, Tree, Verifying, alone_args, compare, each, start};
pub(super) use dispatch::Dispatch;
use draft::Draft;
use fuzz::{Fuzzing, Replay, fuzzed, replayed};
pub use history::History;
use history::{Recorded, Step, recorded};
pub(crate) use history::{histories, last_runs, programs};
pub(in crate::exec) use list::inventory;
pub use list::{Panic, panicked};
use list::{
    doctest_words, gave, identity_of, list_note, listed_cases, named_cases, noted_cases, observed, outcomes,
    runner_identity, unmarked, unstarted,
};
pub(in crate::exec) use room::{Places, Room, places, room};

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use super::{
    Built, Feed, Run,
    action::{Exec, Stop},
    executor, foreign, report,
    reuse::{Decision, Origin, Reason},
    schedule, store_error, weights,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        Cx, Failure, Query,
        inputs::{DirEntries, Drift, followed},
    },
    model::{Id, Interner, Sym, hash::FastMap},
    plan::{Artifact, Input, Lowered, Need, Plan, Request, Units},
    project::{CrateKind, DOCTEST, Root, Selector, TargetFlags, TestIdentity, TestSettings},
    store::{Operation, Store},
    sys::{
        fs::{Edit, EntryKind, Holder, Stat},
        process::{self, Capture, ProcessSpec, Status, same_variable},
        rt::{self, Mutex, Token},
    },
    toolchain::{Lowering, Mode},
};

/// The variables that name one login or one shell of the caller. No test inherits them, so a new SSH session, a `cd` or
/// a script keeps each saved pass. A Linux test can read its environment with no call that the tracer sees, so its pass
/// keys each variable that it gets.
const CALLER: [&str; 7] = [
    "OLDPWD",
    "SHLVL",
    "SSH_CLIENT",
    "SSH_CONNECTION",
    "SSH_TTY",
    "XDG_SESSION_ID",
    "_",
];

/// What `sr test` and `sr bench` ask of the run units of an operation, which the operation lends in the `Report`, and
/// what each run unit gave.
#[derive(Debug, Default)]
pub struct Tests {
    /// The arguments of each harness.
    pub args: Vec<OsString>,
    /// The environment of subrosa, which each run gets first, as `cargo test` gives it: each value exact, also one
    /// that is not UTF-8.
    pub env: Vec<(String, OsString)>,
    /// Test-only variables and the qualified names of their fixture binaries.
    pub fixtures: Vec<(String, String)>,
    /// The admission class of each run unit.
    pub class: Class,
    /// The root test settings, including the environment policy and group limits.
    pub settings: TestSettings,
    /// `--no-capture`: each libtest harness prints the output of each test, and the output of each run prints.
    pub no_capture: bool,
    /// `--no-run`: the build of the run units runs none of them, as `cargo test --no-run` runs no test.
    pub no_run: bool,
    /// `--failed`: each run unit runs only the cases whose last recorded outcome failed.
    pub failed: bool,
    /// `--seed`: the seed of the entropy of each case that runs traced, in place of a new seed for each of its runs.
    pub seed: Option<u64>,
    /// `--verify-reuse`: each case whose pass the store would reuse runs fresh, and its outcome compares with that pass.
    pub verify_reuse: bool,
    /// An affected test run requires evidence that the observer covered the inputs of each omitted case.
    pub affected: bool,
    /// Tracked paths eligible for a compile-fail case comparison against the requested base.
    pub(crate) case_files: Vec<String>,
    /// `--fail-fast`: whether a case failed, so no case starts after it.
    pub fail_fast: Option<Arc<AtomicBool>>,
    /// Whether a full test run permits a serial comparison of two cases (SR5072).
    pub probe_shared: bool,
    /// `--bless`: a compile-fail case whose expected file is missing or differs gives the file, and passes.
    pub bless: bool,
    /// The words of `sr test` before `--`, which select its tests. `None` selects each test.
    pub selector: Option<Selector>,
    /// The reports of `sr test --coverage <format>`.
    pub coverage: Vec<super::Coverage>,
    /// What `sr fuzz` runs of each fuzz crate in place of its replay.
    pub fuzz: Option<Fuzz>,
    /// With `Some`, the build of `sr test --bundle` runs no test, and gives here the record of each run unit.
    pub bundle: Option<super::Bundle>,
    /// The file of the bundle of `sr test --run-bundle`, and the bundle with the run units to run, in place of a build.
    pub bundled: Option<super::Runnable>,
    /// What the merge of the counter files of an instrumented run gave.
    pub merged: Option<super::Merged>,
    /// What each run unit gave, by its place among the run units of the plan.
    pub ran: Vec<(usize, Arc<Tested>)>,
    /// Each crate of a root package that did not run, because the request does not enable each feature that its
    /// `requires` names.
    pub skipped: Vec<Skipped>,
}

fn bundle_fixture() -> Failure {
    vec![Diagnostic::error(
        "SR0005",
        "a test bundle cannot supply fixture programs",
    )]
}

impl Tests {
    /// Apply the root policy once, before thread selection, inventory and execution.
    pub(crate) fn configure(&mut self, settings: &TestSettings) {
        let unset = || CALLER.into_iter().chain(settings.unset_env.iter().map(String::as_str));
        self.env
            .retain(|(name, _)| !unset().any(|key| same_variable(name, key)));
        self.settings.clone_from(settings);
    }

    /// Whether the project declares a runtime program for any test binary.
    pub(crate) fn has_fixtures(&self) -> bool {
        self.settings.groups.iter().any(|group| !group.fixtures.is_empty())
    }

    /// The programs of the groups that take this test binary. Fixtures always select whole binaries.
    fn declared(&self, ids: &[TestIdentity<'_>]) -> impl Iterator<Item = &(String, String)> {
        self.settings
            .candidates(ids)
            .into_iter()
            .flat_map(|at| &self.settings.groups[at].fixtures)
    }

    /// A bundle carries no fixture programs. Refuse a selected consumer before running it.
    pub(crate) fn check_bundle(&self) -> Result<(), Failure> {
        if self.has_fixtures()
            && let Some(runnable) = &self.bundled
            && runnable
                .bundle
                .units
                .iter()
                .any(|u| self.declared(&of_case(&u.identities, None)).next().is_some())
        {
            return Err(bundle_fixture());
        }
        Ok(())
    }

    /// The ordinary binary roots to add after selection, before feature resolution for the fixtures.
    pub(crate) fn fixture_targets(&self, plan: &Units, names: &Interner) -> Result<Vec<String>, Failure> {
        let mut bins = Vec::new();
        for run in units(plan) {
            for (_, bin) in self.declared(&run.identities(plan, names)) {
                if self.bundle.is_some() {
                    return Err(bundle_fixture());
                }
                bins.push(bin.clone());
            }
        }
        Ok(bins)
    }

    /// Whether this request can omit a verified compile-fail comparison on a qualified host.
    pub(crate) fn compare_ui(&self) -> bool {
        let fresh = self.bless
            || self.failed
            || self.verify_reuse
            || self.no_capture
            || !self.coverage.is_empty()
            || !self.args.is_empty();
        self.affected
            && !fresh
            && matches!(
                super::trace::SERVED,
                "aarch64-apple-darwin"
                    | "x86_64-unknown-linux-gnu"
                    | "aarch64-unknown-linux-gnu"
                    | "x86_64-pc-windows-msvc"
            )
    }
}

/// What `sr fuzz` runs of each fuzz crate: a campaign of libFuzzer with its budget, one input, or a
/// minimization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fuzz {
    /// `--runs`: from an empty scratch corpus, so the same command runs the same inputs.
    Runs {
        /// The runs of each campaign.
        runs: u64,
        /// The seed of libFuzzer.
        seed: u64,
    },
    /// `--seconds`: from the scratch corpus of the last campaign.
    Seconds {
        /// The seconds of each campaign.
        seconds: u64,
        /// The seed of libFuzzer, which chooses one when none is given.
        seed: Option<u64>,
    },
    /// `--input`: the absolute path of one file, which the binary runs once.
    Input(PathBuf),
    /// `--minimize`: a merge of the committed corpus and the scratch corpus of `--seconds`.
    Minimize,
}

/// What a campaign of a fuzz crate gave: its counters from the lines of libFuzzer, each `None`
/// when no line gave it, and each input that it found.
#[derive(Clone, Debug, Default)]
pub struct Campaign {
    /// The inputs that it ran: `stat::number_of_executed_units`.
    pub runs: Option<u64>,
    /// The inputs that it added to the scratch corpus: `stat::new_units_added`.
    pub new: Option<u64>,
    /// The seed of libFuzzer: `INFO: Seed:`.
    pub seed: Option<u64>,
    /// The first line of its output that starts with `SUMMARY:`, from libFuzzer or a sanitizer.
    pub summary: Option<String>,
    /// Each file that libFuzzer wrote with `-artifact_prefix`, in name order.
    pub found: Vec<Found>,
}

impl Campaign {
    /// Reads `line`, a line of the standard error of libFuzzer, while the campaign runs, and gives the progress of a
    /// status line ([`progress`]). The counters come from `stat::number_of_executed_units: <n>`,
    /// `stat::new_units_added: <n>`, and `INFO: Seed: <n>`, the last line of each. The output of a target can come
    /// before such a text on its line.
    pub(super) fn read(&mut self, line: &[u8]) -> Option<String> {
        let line = String::from_utf8_lossy(line);
        for (text, count) in [
            ("stat::number_of_executed_units:", &mut self.runs),
            ("stat::new_units_added:", &mut self.new),
            ("INFO: Seed:", &mut self.seed),
        ] {
            let value = (line.rfind(text))
                .and_then(|at| line.get(at + text.len()..))
                .and_then(|value| value.trim().parse().ok());
            if value.is_some() {
                *count = value;
            }
        }
        if self.summary.is_none() && line.starts_with("SUMMARY: ") {
            self.summary = Some(line.trim_end().to_owned());
        }
        progress(&line)
    }
}

/// The progress in the status line `line` of libFuzzer, `#<runs>\t<kind> cov: <c> ft: <f> corp: <inputs>/<size> …
/// exec/s: <s> rss: <m>Mb`, as `81920 runs · cov 1234 · corp 220/4Kb · 2000/s`. The output of a target can come before
/// it on the line. libFuzzer escapes each tab of the dictionary entry of a mutation, so the tab after `#<runs>` is the
/// last tab of the line. `None` for another line, such as `###### Recommended dictionary. ######`, or a line of the
/// input that starts with `#`.
fn progress(line: &str) -> Option<String> {
    let (before, rest) = line.rsplit_once('\t')?;
    let (_, runs) = before.rsplit_once('#')?;
    let kind = rest.split(' ').next()?;
    let digits = !runs.is_empty() && runs.bytes().all(|byte| byte.is_ascii_digit());
    let letters = !kind.is_empty() && kind.bytes().all(|byte| byte.is_ascii_alphabetic());
    if !digits || !letters {
        return None;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    let value = |key: &str| (words.windows(2)).find_map(|pair| (pair[0] == key).then_some(pair[1]));
    let parts = [
        Some(format!("{runs} runs")),
        value("cov:").map(|cov| format!("cov {cov}")),
        value("corp:").map(|corp| format!("corp {corp}")),
        value("exec/s:").map(|exec| format!("{exec}/s")),
    ];
    Some(parts.into_iter().flatten().collect::<Vec<_>>().join(" · "))
}

/// What `sr fuzz --minimize` gave for a fuzz crate: the edits of its committed corpus after
/// a merge that passed, each with the bytes of its file before the edit, and the count of the inputs that the merge
/// kept. A merge in which an input failed gives that input and no edit.
#[derive(Debug, Default)]
pub struct Minimized {
    /// Each edit, with the bytes of its file before the edit, `None` for a new file.
    pub(crate) edits: Vec<(Edit, Option<Vec<u8>>)>,
    /// The inputs that the merge kept.
    pub inputs: usize,
    /// Each file that libFuzzer wrote with `-artifact_prefix` in the merge, in name order.
    pub found: Vec<Found>,
}

/// An input that a campaign found: the kind of its file, such as `crash` or `slow-unit`, and
/// its blob.
#[derive(Clone, Debug)]
pub struct Found {
    /// The name of its file before the last `-`, which libFuzzer gives the SHA-1 of its bytes after.
    pub kind: String,
    /// Its bytes.
    pub blob: Blob,
}

/// A crate of a root package that the plan leaves out for its `requires`, or the cases of a
/// `ui` crate that its `ignore` keeps out.
#[derive(Debug)]
pub struct Skipped {
    /// Its package.
    pub package: String,
    /// Its name.
    pub krate: String,
    /// Its kind. A `ui` crate stands for its cases.
    pub kind: CrateKind,
    /// How many cases of a `ui` crate did not run.
    pub cases: usize,
    /// Each feature of its `requires` that the request does not enable.
    pub features: Vec<String>,
    /// The `ignore` of a `ui` crate that holds, which keeps its cases out.
    pub ignore: Option<String>,
}

impl Skipped {
    /// SR5033: the crate did not run, or the cases of a `ui` crate did not, in one line. `cargo test` skips such a crate
    /// with no message. SR5046 for the cases of a `ui` crate that its `ignore` keeps out, as `cargo test` gives an
    /// ignored test.
    #[must_use]
    pub fn warning(&self) -> Diagnostic {
        let named = match (self.kind, self.cases) {
            (CrateKind::Ui, 1) => format!("the case of the ui crate `{}` of `{}`", self.krate, self.package),
            (CrateKind::Ui, cases) => format!(
                "the {cases} cases of the ui crate `{}` of `{}`",
                self.krate, self.package
            ),
            (kind, _) => named(&self.package, &self.krate, kind),
        };
        if let Some(ignore) = &self.ignore {
            return Diagnostic::warning("SR5046", format!("{named} did not build or run"))
                .note(format!("its `ignore` holds here: `{ignore}`"))
                .help("run them where the condition does not hold, such as with another toolchain or target");
        }
        let features: Vec<String> = self.features.iter().map(|feature| format!("`{feature}`")).collect();
        Diagnostic::warning("SR5033", format!("{named} did not build or run"))
            .note(format!(
                "its `requires` names {}, which the request does not enable",
                features.join(", ")
            ))
            .help(format!("enable it with `--features {}`", self.features.join(",")))
    }
}

/// The admission class of a run unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Class {
    /// Its body takes its complete thread budget from the pool (`sr test`).
    #[default]
    Shared,
    /// It runs alone after the build, with each token of the pool (`sr bench`).
    Exclusive,
}

impl Class {
    /// Its name in a record.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Exclusive => "exclusive",
        }
    }
}

/// What one case of a run gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// It ran and passed.
    Passed,
    /// It ran and failed.
    Failed,
    /// Its harness did not run it, because the source ignores it.
    Ignored,
    /// The arguments did not select it.
    Filtered,
    /// The arguments selected it, and it did not start, because a case failed first under `--fail-fast`.
    Unstarted,
    /// The affected comparison proved the inputs of an earlier pass identical before runner admission.
    Omitted,
}

impl Case {
    /// Its name in a record.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Ignored => "ignored",
            Self::Filtered => "filtered",
            Self::Unstarted => "unstarted",
            Self::Omitted => "omitted",
        }
    }

    /// Whether the run gave it an outcome.
    fn ran(self) -> bool {
        matches!(self, Self::Passed | Self::Failed | Self::Ignored)
    }
}

/// What a run unit gave.
#[derive(Debug)]
pub struct Tested {
    /// The package of its binary.
    pub package: String,
    /// The crate of its binary, or the path of a case of a `ui` crate, which is the name of its one case.
    pub krate: String,
    /// The kind of the crate.
    pub kind: CrateKind,
    /// The `ui` crate that declares a case, by which the case shows.
    pub set: Option<String>,
    /// What runs its cases.
    pub harness: Harness,
    /// How its last process ended, or why no process ran to its end.
    pub status: Result<Status, Diagnostic>,
    /// Its admission class.
    pub class: Class,
    /// The microseconds of its list and its run.
    pub duration: u64,
    /// The highest peak footprint in bytes of the processes of a run of one process, when the host observed it.
    pub peak: Option<u64>,
    /// The CPU microseconds of the processes of a run of one process: the user and system time of each tree.
    pub cpu: Option<u64>,
    /// The microseconds of its run from its grant to its end: the wall time of its processes. 0 with no grant.
    pub granted: u64,
    /// Each case with what it gave, in the order of the list.
    pub cases: Vec<(String, Case)>,
    /// The inputs that the compile-fail comparator covered in a fresh pass.
    pub(super) ui_coverage: Option<B3>,
    /// The standard output of its last process, when it wrote some.
    pub stdout: Option<Blob>,
    /// The standard error of its last process, when it wrote some.
    pub stderr: Option<Blob>,
    /// The slow limit in seconds, its table, and the duration of the longest attempt that exceeded it.
    pub slow: Option<(u32, String, Duration)>,
    /// Each case that failed, then passed on a retry, with the attempt that passed and the attempts that its settings
    /// allow: a flaky case.
    pub flaky: Vec<(String, u32, u32)>,
    /// Whether `--failed` found no history of the run unit, so each of its cases ran.
    pub unrecorded: bool,
    /// Whether the corpus of its fuzz crate holds no input, so its one case is the empty input.
    pub inputless: bool,
    /// Whether a process of the run left a process running that the tree killed: a leak.
    pub leaked: bool,
    /// What each case that ran in a process of its own gave, in the order of `cases`.
    pub alone: Vec<Alone>,
    /// Whether it is a libtest binary whose cases run in one process, as a group with `process = "shared"` sets.
    pub shared_process: bool,
    /// The passing pair that reproduced the failure when its second case ran alone again (SR5072).
    pub comparison: Option<(usize, usize)>,
    /// One decision for a shared process, or one per case in inventory order.
    decision: Decision,
    decisions: Vec<Decision>,
    /// Each reused pass in inventory order, with its case index, origin, and seed. It started no process.
    pub reused: Vec<(usize, Origin, Option<u64>)>,
    /// Each pass that `--verify-reuse` ran fresh in place of its reuse, in inventory order.
    pub verified: Vec<Verified>,
    /// The full key of the process tree of a run of one process, when its trace can key it, and its entropy: of
    /// its last traced process, or of the pass that stands for its run. Each case of the run shares them.
    pub tree: (Option<B3>, Option<Entropy>),
    /// The private temporary directory of a run of one process that failed and left a file there.
    pub kept: Option<PathBuf>,
    /// The expected file that `--bless` writes for a compile-fail case.
    pub blessed: Option<super::Blessed>,
    /// What a campaign of `sr fuzz` gave.
    pub campaign: Option<Campaign>,
    /// The file of `sr fuzz --input` that its one process ran, and whether it is a file of the corpus of its crate.
    pub input: Option<(PathBuf, bool)>,
    /// What `sr fuzz --minimize` gave: empty when its merge failed.
    pub minimized: Option<Minimized>,
    /// SR5038 when the host refused a process of the run unit a write below the saved workspace of a draft. The draft
    /// then has no verdict.
    pub refused: Option<Diagnostic>,
    /// Whether it ended before its first process, because a sweep removed its program. The build links the program, then
    /// starts it again.
    pub(super) unlinked: bool,
}

/// The entropy of the last run of a case, or of a run of one process, that ran traced with a seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entropy {
    /// The seed of its last process, which `sr test --seed` gives again.
    pub seed: u64,
    /// The seed of its last process that failed before a retry, when a later process ran: the failure of a flaky case.
    /// A run of one process keeps none.
    pub failed: Option<u64>,
    /// Whether an image of its last process requested entropy that the tracer did not serve, so the seed does not fix
    /// each byte of it.
    pub host: bool,
    /// Whether an image of its last process took bytes that the seed fixes.
    pub drawn: bool,
}

impl Entropy {
    /// The seed that the history keeps. A pass that took no random data has none, because it stands for each seed.
    fn kept(self, failed: bool) -> Option<u64> {
        (self.drawn || failed).then_some(self.seed)
    }
}

/// What one case gave in a process of its own. An input of a replay holds the process that
/// ended with it.
#[derive(Clone, Debug)]
pub struct Alone {
    /// The case, by its place among the cases of its run unit.
    pub case: usize,
    /// How its last process ended, or why no process ran to its end.
    pub status: Result<Status, Diagnostic>,
    /// The microseconds of its processes.
    pub duration: u64,
    /// The highest peak footprint in bytes of its processes, when the host observed it.
    pub peak: Option<u64>,
    /// Whether it ran on the grant of its run, and not on a grant of its group.
    pub own: bool,
    /// The peak in bytes of a tree of its processes that the kernel killed for memory, after which it ran once more
    /// alone (SR5068).
    pub oom: Option<u64>,
    /// The slow limit in seconds, its table, and the duration of the longest attempt that exceeded it.
    pub slow: Option<(u32, String, Duration)>,
    /// Whether a process of the case left a process running that the tree killed: a leak.
    pub leaked: bool,
    /// The full key of its last run, when that run was traced and its trace can key it.
    pub key: Option<B3>,
    /// The entropy of its last run, when that run was traced with a seed.
    pub entropy: Option<Entropy>,
    /// The standard output of its last process, kept when the case failed or `--no-capture` shows it.
    pub stdout: Option<Blob>,
    /// The standard error of its last process, kept as its standard output is.
    pub stderr: Option<Blob>,
    /// Its private temporary directory, when the case failed and left a file there.
    pub kept: Option<PathBuf>,
}

/// A pass that `sr test --verify-reuse` ran fresh in place of its reuse, and how the fresh run compares with it.
#[derive(Clone, Debug)]
pub struct Verified {
    /// The case, by its place among the cases of its run unit.
    pub case: usize,
    /// The record of the pass.
    pub origin: Origin,
    /// How the fresh run differed from the pass, or `None` when it passed too.
    pub differed: Option<Differed>,
}

/// How the fresh run of a reused pass differed from the pass: its first fresh process did not pass.
#[derive(Clone, Debug)]
pub struct Differed {
    /// What the fresh processes gave the case.
    pub outcome: Fresh,
    /// Each observed input whose value differs between the trace of the record and that of the last fresh process, or
    /// why the last fresh process keys no inputs ([`super::reuse::differences`]).
    pub inputs: Result<Vec<String>, String>,
    /// The output of the first fresh process as blobs of the store: its standard output, then its standard error. The
    /// output of the last process is that of the case, or of its run of one process.
    pub(super) first: [Option<Blob>; 2],
    /// The files in `target/` that keep the standard output and the standard error of the first fresh process, then of
    /// the last one ([`kept`]).
    pub outputs: Vec<PathBuf>,
}

/// What the fresh processes of a reused pass gave its case, when it did not pass again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fresh {
    /// Each fresh process failed: reuse missed an input.
    Failed,
    /// A fresh process failed, and a later one passed: the test is flaky, and reuse is not at fault.
    Flaky,
    /// The fresh process gave the case no result.
    Absent,
    /// The case passed, and the first fresh process of its run of one process ended with the status `first`. A later
    /// process ended with 0 when `flaky`.
    Ended {
        /// The status of the first fresh process.
        first: Status,
        /// Whether a later fresh process ended with 0.
        flaky: bool,
    },
}

/// Only the process fields of a JSON case. The suite keeps diagnostics, replay inputs and output paths.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CaseProcess {
    pub(crate) status: Result<Status, &'static str>,
    pub(crate) duration: u64,
    pub(crate) output: [Option<B3>; 2],
}

impl From<&Alone> for CaseProcess {
    fn from(process: &Alone) -> Self {
        Self {
            status: process.status.as_ref().copied().map_err(|error| error.code),
            duration: process.duration,
            output: [&process.stdout, &process.stderr].map(|blob| blob.as_ref().map(|blob| blob.digest)),
        }
    }
}

/// A final case that reaches the reader before the rest of its suite.
#[derive(Debug)]
pub(crate) struct Streamed {
    pub(crate) unit: Arc<(String, String, CrateKind)>,
    pub(crate) verifying: bool,
    name: String,
    outcome: Case,
    alone: Option<CaseProcess>,
    origin: Option<Origin>,
    differed: Option<bool>,
    decision: Decision,
    seed: Option<u64>,
}

impl Streamed {
    pub(crate) fn report(&self) -> (CaseReport<'_>, Option<CaseProcess>) {
        let case = CaseReport {
            name: &self.name,
            outcome: self.outcome,
            origin: self.origin.as_ref(),
            differed: self.differed,
            decision: &self.decision,
            seed: self.seed,
        };
        (case, self.alone)
    }
}

/// The outcome and reuse decision of one listed case.
pub(crate) struct CaseReport<'a> {
    pub(crate) name: &'a str,
    pub(crate) outcome: Case,
    pub(crate) origin: Option<&'a Origin>,
    /// Whether a fresh run differed from its saved pass. Only the final suite holds the evidence.
    pub(crate) differed: Option<bool>,
    pub(crate) decision: &'a Decision,
    pub(crate) seed: Option<u64>,
}

impl CaseReport<'_> {
    pub(crate) fn result(&self) -> Reason {
        match self.outcome {
            Case::Failed => Reason::Failure,
            Case::Ignored => Reason::Ignored,
            Case::Unstarted => Reason::Stopped,
            Case::Omitted => Reason::Omitted,
            Case::Filtered => Reason::Unchecked,
            Case::Passed => self.decision.result,
        }
    }

    /// What ended the reuse of its pass. It says nothing about a failure.
    pub(crate) fn cause(&self) -> Option<&str> {
        (self.decision.cause.as_deref()).filter(|_| self.outcome == Case::Passed)
    }
}

impl Tested {
    /// Whether it failed: its last process did not exit with 0, or a case failed.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.process_failed() || self.cases.iter().any(|(_, case)| *case == Case::Failed)
    }

    pub(crate) fn process_failed(&self) -> bool {
        !matches!(self.status, Ok(Status::Exited(0)))
    }

    /// The run unit in a sentence: its crate and its package, or the `ui` crate of a case.
    #[must_use]
    pub fn named(&self) -> String {
        match (self.harness, &self.set) {
            (Harness::Doctest, _) => format!("the doctests of `{}`", self.package),
            (_, Some(set)) => named(&self.package, set, CrateKind::Ui),
            _ => named(&self.package, &self.krate, self.kind),
        }
    }

    /// The crate by which it shows: that of its binary, or the `ui` crate of a case.
    #[must_use]
    pub fn shown(&self) -> &str {
        self.set.as_deref().unwrap_or(&self.krate)
    }

    /// Its name as a suite of tests: its package, then its kind and the crate by which it shows, or `doctest` for the
    /// doctests of a library.
    #[must_use]
    pub fn suite(&self) -> String {
        match self.harness {
            Harness::Doctest => format!("{}::doctest", self.package),
            _ => format!("{}::{}/{}", self.package, self.kind.as_str(), self.shown()),
        }
    }

    /// Whether each case runs in a process of its own.
    pub(crate) fn each_alone(&self) -> bool {
        self.harness == Harness::Libtest && !self.shared_process
    }

    /// Joins the ordered process, reuse, and verification records to the inventory by numeric case index.
    pub(crate) fn reports(&self) -> impl Iterator<Item = (CaseReport<'_>, Option<&Alone>)> {
        let mut processes = self.alone.iter().peekable();
        let mut reused = self.reused.iter().peekable();
        let mut verified = self.verified.iter().peekable();
        self.cases.iter().enumerate().map(move |(at, (name, outcome))| {
            let alone = processes.next_if(|process| process.case == at);
            let pass = reused.next_if(|(case, ..)| *case == at);
            let case = CaseReport {
                name,
                outcome: *outcome,
                origin: pass.map(|(_, origin, _)| origin),
                decision: self.decisions.get(at).unwrap_or(&self.decision),
                differed: verified
                    .next_if(|verified| verified.case == at)
                    .map(|check| check.differed.is_some()),
                seed: self.case_seed(*outcome, alone, pass.and_then(|(_, _, seed)| *seed)),
            };
            (case, alone)
        })
    }

    fn case_seed(&self, outcome: Case, alone: Option<&Alone>, reused: Option<u64>) -> Option<u64> {
        let shared = match outcome {
            Case::Filtered | Case::Unstarted | Case::Omitted => None,
            _ => self.tree.1.map(|entropy| entropy.seed),
        };
        alone
            .and_then(|process| Some(process.entropy?.seed))
            .or(reused)
            .or(shared)
    }

    /// The seed of the traced process or reused pass for the case at `at`.
    #[must_use]
    pub fn seed(&self, at: usize) -> Option<u64> {
        let outcome = self.cases.get(at)?.1;
        let alone = self
            .alone
            .binary_search_by_key(&at, |process| process.case)
            .ok()
            .map(|i| &self.alone[i]);
        let reused = self
            .reused
            .binary_search_by_key(&at, |(case, ..)| *case)
            .ok()
            .and_then(|i| self.reused[i].2);
        self.case_seed(outcome, alone, reused)
    }

    /// The case at `at` in a sentence: its name, then its run unit.
    #[must_use]
    pub fn case(&self, at: usize) -> String {
        format!("`{}` of {}", self.cases[at].0, self.named())
    }

    /// The count of its cases that ran.
    fn ran(&self) -> usize {
        let ran = |case: &Case| matches!(case, Case::Passed | Case::Failed);
        self.cases.iter().filter(|(_, case)| ran(case)).count()
    }

    /// Its warnings: SR5026 for each flaky case, SR5025 for a slow process, SR5039 for a process that left another
    /// running, SR5068 for each case that ran once more alone after the kernel killed it for memory, SR5072 for each
    /// case that failed alone and passed in one process, then SR5028 when `--failed` found no history of it, and SR5063
    /// for a fuzz crate with no input.
    #[must_use]
    pub fn warnings(&self) -> Vec<Diagnostic> {
        let named = self.named();
        let each = match self.ran() {
            0 | 1 => String::new(),
            tests => format!(" for each of its {tests} tests"),
        };
        let ran = (self.slow.iter().map(|slow| (named.clone(), each.as_str(), slow)))
            .chain((self.alone.iter()).filter_map(|alone| Some((self.case(alone.case), "", alone.slow.as_ref()?))));
        let slow = ran.map(|(ran, each, (slow, table, elapsed))| {
            let warning = Diagnostic::warning("SR5025", format!("a run of {ran} took longer than {slow} s{each}"));
            warning
                .note(format!(
                    "`slow` in the `{table}` table of the root `subrosa.toml` sets this limit"
                ))
                .note(format!(
                    "the longest attempt took {}.{:03} s",
                    elapsed.as_secs(),
                    elapsed.subsec_millis()
                ))
        });
        let flaky = self.flaky.iter().map(|(name, attempt, total)| {
            // A traced case names the seed of its failure and of its pass.
            let seeds = (self.alone.iter())
                .find(|alone| self.cases[alone.case].0 == *name)
                .and_then(|alone| alone.entropy)
                .and_then(|entropy| Some((entropy.failed?, entropy.seed)));
            let message = match (self.harness, seeds) {
                (Harness::Custom, _) => format!("{named} failed, then passed on attempt {attempt} of {total}"),
                (_, Some((failed, seed))) => format!(
                    "`{name}` of {named} failed with seed {failed:016x}, then passed on attempt {attempt} of {total} \
                     with seed {seed:016x}"
                ),
                _ => format!("`{name}` of {named} failed, then passed on attempt {attempt} of {total}"),
            };
            Diagnostic::warning("SR5026", message).note("subrosa counts a flaky test as passed")
        });
        let unrecorded = self.unrecorded.then(|| {
            let message = format!("{named} has no recorded outcome, so `--failed` runs each of its tests");
            Diagnostic::warning("SR5028", message).note("each run of `sr test` records the outcome of each test")
        });
        let leaked = (self.leaked.then(|| named.clone()).into_iter())
            .chain((self.alone.iter().filter(|alone| alone.leaked)).map(|alone| self.case(alone.case)))
            .map(|ran| {
                Diagnostic::warning("SR5039", format!("{ran} left a process running after it ended"))
                    .note(format!(
                        "a process of its tree still ran {} ms after the test ended, and subrosa killed it",
                        crate::sys::process::LINGER.as_millis()
                    ))
                    .help("wait for each process that the test starts, or end it before the test ends")
            });
        // A case that the kernel killed for memory beside other tests ran once more alone.
        let rerun = (self.alone.iter()).filter_map(|alone| {
            let message = format!(
                "{} ran out of memory, so subrosa ran it once more alone",
                self.case(alone.case)
            );
            Some(Diagnostic::warning("SR5068", message).note(format!(
                "the kernel killed its tree for memory at a peak of {} MiB, beside other tests",
                alone.oom?.div_ceil(1024 * 1024)
            )))
        });
        let shared = self.comparison.map(|(before, failed)| {
            Diagnostic::warning(
                "SR5072",
                format!(
                    "{} failed twice alone and passed after `{}` in one process",
                    self.case(failed),
                    self.cases[before].0
                ),
            )
            .note("the comparison used the same seed and one test thread. The failure still counts")
            .help("check which state the earlier test sets. Make each test set up the state it needs")
        });
        let inputless = self.inputless.then(|| {
            let message = format!(
                "{named} has no input in `corpus/{}/`, so `sr test` replays only the empty input",
                self.krate
            );
            Diagnostic::warning("SR5063", message).help("commit an input to the corpus")
        });
        flaky
            .chain(slow)
            .chain(leaked)
            .chain(rerun)
            .chain(shared)
            .chain(unrecorded)
            .chain(inputless)
            .collect()
    }

    /// SR5062 when it is a run of `sr fuzz` that failed. For a campaign: how its process ended, the first `SUMMARY:`
    /// line, the kind and the blob of each input that it found, its seed, and the command that runs one of them alone,
    /// with the package and the words `options` that change the binary. For one input: its file, and how its process
    /// ended. For a minimization: as for a campaign, with no summary and no seed. The help to copy an input into the
    /// corpus comes only for a campaign, and for one input that is no file of the corpus.
    #[must_use]
    pub fn fuzz_failure(&self, options: &[String]) -> Option<Diagnostic> {
        let status = *self.status.as_ref().ok().filter(|_| self.failed())?;
        let regression = |what: &str| {
            format!(
                "fix the cause, then copy {what} into `corpus/{}/` of the package as a regression",
                self.krate
            )
        };
        if let Some((input, committed)) = &self.input {
            let message = format!(
                "the input `{}` of {} failed: {}",
                input.display(),
                self.named(),
                status.ended(None)
            );
            let error = Diagnostic::error("SR5062", message);
            return Some(match committed {
                true => error,
                false => error.help(regression("the input")),
            });
        }
        let campaign = self.campaign.as_ref();
        let (what, found) = match (&self.minimized, campaign) {
            (Some(minimized), _) => ("minimization", &minimized.found),
            (None, Some(campaign)) => ("campaign", &campaign.found),
            (None, None) => return None,
        };
        // A merge goes on after an input fails in it, and exits with 0.
        let ended = match status {
            Status::Exited(0) => "an input failed".to_owned(),
            status => status.ended(None),
        };
        let mut error = Diagnostic::error("SR5062", format!("the {what} of {} failed: {ended}", self.named()));
        if let Some(summary) = campaign.and_then(|campaign| campaign.summary.as_ref()) {
            error = error.note(format!("its output gives `{summary}`"));
        }
        for found in found {
            error = error.note(format!(
                "it found the {} input `{}`",
                found.kind,
                found.blob.path.display()
            ));
        }
        error = error.note(match found.is_empty() {
            true => "it found no input",
            false => "the path in the output of libFuzzer names no file now: the blob is the input",
        });
        if let Some(seed) = campaign.and_then(|campaign| campaign.seed) {
            error = error.note(format!("its seed is {seed}"));
        }
        if self.minimized.is_some() {
            error = error.note("no corpus changes");
        }
        if found.is_empty() {
            return Some(error);
        }
        if let Some(failing) = found.iter().find(|found| found.kind != "slow-unit") {
            let mut command = format!("sr fuzz {} -p {}", self.krate, self.package);
            for option in options {
                command.push(' ');
                command.push_str(option);
            }
            let path = crate::format::response::quote_shell(&failing.blob.path.to_string_lossy());
            error = error.help(format!("run the input alone with `{command} --input {path}`"));
        }
        // An input of a merge came from a corpus.
        Some(match self.minimized {
            Some(_) => error,
            None => error.help(regression("each input")),
        })
    }
}

/// The crate `krate` of the kind `kind` of `package` in a sentence.
pub(super) fn named(package: &str, krate: &str, kind: CrateKind) -> String {
    match kind {
        CrateKind::Lib | CrateKind::ProcMacro => format!("the library of `{package}`"),
        CrateKind::Bin => format!("the binary `{krate}` of `{package}`"),
        CrateKind::Ui => format!("the ui crate `{krate}` of `{package}`"),
        CrateKind::Fuzz => format!("the fuzz crate `{krate}` of `{package}`"),
        kind => format!("the {} `{krate}` of `{package}`", kind.as_str()),
    }
}

/// What runs the cases of a run unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    /// A binary that links the libtest harness.
    Libtest,
    /// A binary with its own `main` (`harness = false`): one case.
    Custom,
    /// `rustdoc --test`, which compiles the doctests of a library and runs them with libtest.
    Doctest,
    /// No process: the diagnostics of the compile of a compile-fail case against its expected file.
    Ui,
    /// A fuzz crate: libFuzzer runs each input of its corpus once, many in one process.
    Fuzz,
}

impl Harness {
    /// Its name in a record.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Libtest => "libtest",
            Self::Custom => "custom",
            Self::Doctest => "doctest",
            Self::Ui => "ui",
            Self::Fuzz => "fuzz",
        }
    }

    /// The case name that a selector can match in the list from this harness.
    pub(crate) fn listed_name(self, name: &str) -> Option<&str> {
        match self {
            Self::Libtest => Some(name),
            Self::Doctest => Some(unmarked(name)),
            Self::Custom | Self::Ui | Self::Fuzz => None,
        }
    }

    /// The kind of a test that it runs for a selector, of a crate of `kind`.
    pub(crate) fn kind(self, kind: CrateKind) -> &'static str {
        match self {
            Self::Doctest => DOCTEST,
            Self::Libtest | Self::Custom | Self::Ui | Self::Fuzz => kind.as_str(),
        }
    }
}

/// A run unit of a plan: a test or bench binary, by the unit that links it, a compile-fail case, by the unit
/// that compiles it, or the doctests of a library, by the library and their entry in `Units::doctests`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunUnit {
    Binary(usize),
    Doctests { lib: usize, at: usize },
}

impl RunUnit {
    /// The unit that names it: of its binary, or its library.
    pub(super) const fn unit(self) -> usize {
        match self {
            Self::Binary(unit) | Self::Doctests { lib: unit, .. } => unit,
        }
    }

    /// What it needs before it starts: the link of its binary and of each binary that its tests run
    /// (`CARGO_BIN_EXE_<name>`), or each library that the doctests link. A library ends after each library that it
    /// links.
    pub(super) fn needs(self, units: &Units) -> Vec<Need> {
        let need = |unit: usize, artifact| Need {
            action: u32::try_from(unit).unwrap_or(u32::MAX),
            artifact,
        };
        match self {
            Self::Binary(unit) => (std::iter::once(unit).chain(units.units[unit].exes().map(Id::index)))
                .map(|unit| need(unit, Artifact::File))
                .collect(),
            Self::Doctests { lib, at } => {
                let linked = (units.doctests[at].1.iter()).filter_map(|input| match *input {
                    Input::Link { unit, .. } => Some(unit.index()),
                    _ => None,
                });
                (std::iter::once(lib).chain(linked))
                    .map(|unit| need(unit, Artifact::Library))
                    .collect()
            }
        }
    }

    /// The key of its history note: its workspace, package, crate, kind, harness, and target, then the profile and the
    /// features of its unit. So another profile or context keeps its own history. Each compile-fail case of a `ui`
    /// crate takes the crate in place of its own, so the cases of one `ui` crate share one note.
    fn history(self, units: &Units, names: &Interner, workspace: &str) -> String {
        let u = &units.units[self.unit()];
        let krate = match (self.harness(units), u.set) {
            (Harness::Ui, Some(set)) => set,
            _ => u.krate,
        };
        let (package, krate, triple) = (names.text(u.package), names.text(krate), names.text(u.triple));
        let (kind, harness) = (u.kind.as_str(), self.harness(units).as_str());
        let profile = names.text(units.profile);
        let features: Vec<&str> = u.features.iter().map(|(feature, _)| names.text(*feature)).collect();
        history_key(
            workspace,
            [package, krate, kind, harness, triple, profile, &features.join(",")],
        )
    }

    /// Whether `selector` can take a test of it, of `units`, by its [`RunUnit::identities`].
    fn selected(self, units: &Units, names: &Interner, selector: &Selector) -> bool {
        selector.takes(&self.identities(units, names))
    }

    /// Its identities, of `units`: its package, its crate, and its kind, and the name of its
    /// one test when the plan knows it. A compile-fail case is named by its file, and a custom harness by its crate. A
    /// case is of its `ui` crate and of kind `ui`, and it is also the test that its `ui` crate replaces ([`identities`]).
    fn identities<'n>(self, units: &'n Units, names: &'n Interner) -> Vec<TestIdentity<'n>> {
        let u = &units.units[self.unit()];
        // A case of a `ui` crate is of that crate and of kind `ui`, also a pass case, which builds as a test.
        let (krate, kind) = match u.set {
            Some(set) => (set, CrateKind::Ui.as_str()),
            None => (u.krate, self.harness(units).kind(u.kind)),
        };
        let own = (
            (names.text(u.package), names.text(krate), kind),
            self.name(units, names),
        );
        identities(units, names, (u.package, u.set), own)
    }

    /// The name of its one test, of `units`, when the plan knows it: a compile-fail case by
    /// its file, and a custom harness by its crate. `None` for a run that lists its cases.
    fn name<'n>(self, units: &Units, names: &'n Interner) -> Option<&'n str> {
        let u = &units.units[self.unit()];
        match self.harness(units) {
            Harness::Ui => Some(names.text(u.path)),
            Harness::Custom => Some(names.text(u.krate)),
            Harness::Libtest | Harness::Doctest | Harness::Fuzz => None,
        }
    }

    pub(super) fn harness(self, units: &Units) -> Harness {
        match self {
            Self::Binary(unit) if units.units[unit].harness => Harness::Libtest,
            Self::Binary(unit) if units.units[unit].kind == CrateKind::Ui => Harness::Ui,
            Self::Binary(unit) if units.units[unit].kind == CrateKind::Fuzz => Harness::Fuzz,
            Self::Binary(_) => Harness::Custom,
            Self::Doctests { .. } => Harness::Doctest,
        }
    }
}

/// The runner of the tests of a target: the program that starts each process of a run unit,
/// with its arguments before the binary.
#[derive(Debug)]
pub(super) struct Runner {
    pub(super) triple: Sym,
    /// Its program, as the manifest names it ([`program`]).
    pub(super) program: String,
    pub(super) args: Vec<String>,
    /// Whether rustdoc starts each doctest through it (`--test-runtool`).
    pub(super) doctests: bool,
}

/// The program `word` of a runner: a path from `root`, or a name alone, which each start finds in `PATH`, as Cargo does.
pub(super) fn program(root: &Path, word: &str) -> PathBuf {
    match word.contains(['/', '\\']) {
        true => root.join(word),
        false => word.into(),
    }
}

/// The program that starts `binary`, and its arguments: `binary` itself, or `runner` with its own arguments before it.
pub(super) fn through(runner: Option<&(PathBuf, Vec<String>)>, binary: &Path) -> (PathBuf, Vec<OsString>) {
    let Some((program, args)) = runner else {
        return (binary.to_owned(), Vec::new());
    };
    let args = args.iter().map(OsString::from).chain([binary.into()]);
    (program.clone(), args.collect())
}

/// The runner of each target of `lowering`: that of the first entry of `targets`, in the
/// order of the manifest, whose condition holds on the target and that names one. `doctests` says whether rustdoc takes
/// a runner.
pub(super) fn runners(lowering: &Lowering, targets: &[TargetFlags], doctests: bool) -> Vec<Runner> {
    (lowering.targets())
        .filter_map(|(triple, facts)| {
            let entry = (targets.iter())
                .find(|entry| !entry.runner.is_empty() && facts.holds(&entry.condition, &|_, _| false))?;
            let (program, args) = entry.runner.split_first()?;
            Some(Runner {
                triple: *triple,
                program: program.clone(),
                args: args.to_vec(),
                doctests,
            })
        })
        .collect()
}

/// The corpus of each fuzz crate of the run units `tests` of `units`, by its unit: whether its directory
/// holds an entry, which a campaign reads, and its inputs ([`inputs`]). The listing is an input of the engine, so it
/// starts no process.
pub(super) async fn corpora(
    cx: &mut Cx<'_>,
    root: &Root,
    (units, tests): (&Units, &[RunUnit]),
) -> Result<FastMap<usize, (bool, Result<Vec<String>, String>)>, Failure> {
    let mut corpora = FastMap::default();
    for run_unit in tests.iter().filter(|run_unit| run_unit.harness(units) == Harness::Fuzz) {
        let u = &units.units[run_unit.unit()];
        let dir = {
            let names = cx.names().read();
            corpus(&root.dir, names.text(u.dir), names.text(u.krate))
        };
        corpora.insert(run_unit.unit(), inputs(cx, &dir).await?);
    }
    Ok(corpora)
}

/// The corpus of the fuzz crate `krate` of the package in `dir` below the root `root`: `corpus/<crate>/` of the
/// package.
pub(super) fn corpus(root: &Path, dir: &str, krate: &str) -> PathBuf {
    root.join(dir).join("corpus").join(krate)
}

/// Whether the corpus at `dir` holds an entry, then its inputs: the name of each file, in name order. A corpus that does
/// not exist holds none. A name that is no UTF-8 is the error: a case has a UTF-8 name, and the lines of libFuzzer name
/// each input.
async fn inputs(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<(bool, Result<Vec<String>, String>), Failure> {
    let (listed, mut files) = (cx.get::<DirEntries>(dir).await?, Vec::new());
    for entry in listed.iter().flatten() {
        if followed(cx, dir, entry).await? == EntryKind::File {
            files.push(
                (entry.name.to_str().map(str::to_owned)).ok_or_else(|| entry.name.to_string_lossy().into_owned()),
            );
        }
    }
    Ok((
        (*listed).as_ref().is_some_and(|entries| !entries.is_empty()),
        files.into_iter().collect(),
    ))
}

/// SR5064: the corpus of the fuzz crate `named` holds a file whose name is no UTF-8, `name`.
fn unnamed(named: &str, name: &str) -> Diagnostic {
    let message = format!("the corpus of {named} holds a file whose name is no UTF-8: `{name}`");
    Diagnostic::error("SR5064", message)
        .help("rename the file: the name of a case is UTF-8, as libFuzzer names each input that it finds")
}

/// A blob of the store: the digest of its bytes, and its file.
#[derive(Clone, Debug)]
pub struct Blob {
    /// The BLAKE3 digest of its bytes.
    pub digest: B3,
    /// Its file.
    pub path: PathBuf,
}

/// Each identity of a test of `units` in the crate `set` of `package`: `own`, then each test that
/// the crate replaces when it is a `ui` crate. So each term that takes a replaced test
/// takes each case of its `ui` crate, and `!` before such a term keeps each case out.
fn identities<'n>(
    units: &'n Units,
    names: &'n Interner,
    (package, set): (Sym, Option<Sym>),
    own: TestIdentity<'n>,
) -> Vec<TestIdentity<'n>> {
    let replaced = (units.replaced.iter())
        .filter(|((at, ui), ..)| (*at, Some(*ui)) == (package, set))
        .map(|(_, (krate, kind), test)| {
            let krate = (names.text(package), names.text(*krate), kind.as_str());
            (krate, Some(test.as_str()))
        });
    [own].into_iter().chain(replaced).collect()
}

/// A [`TestIdentity`] that owns its text.
type Owned = ((String, String, String), Option<String>);

/// The identities `identities` of a run unit, with `name` as the name of its own: that of a case, or `None` for a case
/// whose name the plan does not know.
fn of_case<'i>(identities: &'i [Owned], name: Option<&'i str>) -> Vec<TestIdentity<'i>> {
    (identities.iter().enumerate())
        .map(|(at, ((package, krate, kind), own))| {
            let named = if at == 0 { name } else { own.as_deref() };
            ((package.as_str(), krate.as_str(), kind.as_str()), named)
        })
        .collect()
}

/// The ID of each root of `units` whose run unit `selector` can take: the unit of the run unit, or
/// its library for doctests. A root that runs no test is no such root.
pub(crate) fn chosen(units: &Units, names: &Interner, selector: &Selector) -> Vec<B3> {
    (self::units(units).into_iter())
        .filter(|run| run.selected(units, names, selector))
        .map(|run| units.units[run.unit()].id)
        .collect()
}

/// The key of the history note of a run unit in the workspace `workspace`: its workspace, then
/// `of`, its package, crate, kind, harness, target, profile, and features, each after one space.
pub(super) fn history_key(workspace: &str, of: [&str; 7]) -> String {
    format!("{workspace} {}", of.join(" "))
}

/// The run units of `units`, in plan order: each root that links a test, bench, or fuzz binary, each compile-fail case,
/// and the doctests of each root library (`Units::doctests`).
pub(super) fn units(units: &Units) -> Vec<RunUnit> {
    let mut roots: Vec<usize> = units.roots.iter().map(|root| root.index()).collect();
    roots.sort_unstable();
    (roots.iter().copied())
        .filter_map(|unit| {
            if units.units[unit].test_binary() {
                Some(RunUnit::Binary(unit))
            } else {
                (units.doctests.iter())
                    .position(|(lib, _)| lib.index() == unit)
                    .map(|at| RunUnit::Doctests { lib: unit, at })
            }
        })
        .collect()
}

/// Resolve a fixture once per link, even when several groups use it under different names.
#[derive(Debug)]
pub(super) struct Fixture {
    pub(super) unit: Id<crate::plan::Unit>,
    placed: std::sync::OnceLock<Result<(), Diagnostic>>,
}

/// The links and runtime programs that one run needs, with its keys for memory admission and history.
#[derive(Debug)]
pub(super) struct Scheduled {
    pub(super) krate: String,
    pub(super) needs: Vec<Need>,
    pub(super) fixtures: Vec<(String, Arc<Fixture>)>,
    pub(super) admission: crate::format::admission::Unit,
    pub(super) history: String,
}

/// What the scheduler reads of each run unit of `exec`, in their order.
pub(super) fn scheduled(exec: &Exec<'_>, tests: &Tests) -> Result<Vec<Scheduled>, Failure> {
    let names = exec.names.read();
    let mut bins = FastMap::default();
    let declared = tests.has_fixtures();
    if !tests.fixtures.is_empty() || declared {
        for &unit in &exec.units.roots {
            let u = &exec.units.units[unit.index()];
            if u.kind == CrateKind::Bin && !u.harness {
                bins.insert(
                    (names.text(u.package), names.text(u.krate)),
                    Arc::new(Fixture {
                        unit,
                        placed: std::sync::OnceLock::new(),
                    }),
                );
            }
        }
    }
    (exec.tests.iter())
        .map(|&run| {
            let u = &exec.units.units[run.unit()];
            let admission = crate::format::admission::Unit {
                key: u.id,
                work: crate::format::admission::Work::Test,
            };
            let mut needs = run.needs(exec.units);
            let mut fixtures = Vec::<(String, Arc<Fixture>)>::new();
            let ids = declared.then(|| run.identities(exec.units, &names));
            let declared = ids.iter().flat_map(|ids| tests.declared(ids));
            for (name, target) in tests.fixtures.iter().chain(declared) {
                let Some(program) = target.split_once('/').and_then(|key| bins.get(&key)) else {
                    return Err(vec![Diagnostic::error(
                        "SR4006",
                        format!("fixture `{target}` needs features outside the default set"),
                    )]);
                };
                if fixtures.iter().any(|(key, _)| same_variable(key, name)) {
                    return Err(vec![Diagnostic::error(
                        "SR1003",
                        format!("two fixtures set `{name}` for the same test binary"),
                    )]);
                }
                fixtures.push((name.clone(), Arc::clone(program)));
                let file = Need {
                    action: program.unit.raw(),
                    artifact: Artifact::File,
                };
                if !needs.contains(&file) {
                    needs.push(file);
                }
            }
            Ok(Scheduled {
                krate: names.text(u.krate).to_owned(),
                needs,
                fixtures,
                admission,
                history: run.history(exec.units, &names, &exec.workspace),
            })
        })
        .collect()
}

/// The run of each run unit of a plan that its build did not run. It reads `Drift`, so each operation runs each test
/// again, and `Built`, so a warm build keys no action. What each one gave goes to the `Report`. The value is the number
/// of run units.
#[derive(Debug)]
pub(crate) struct Runs;

impl Query for Runs {
    const NAME: &'static str = "Runs";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = usize;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<usize, Failure> {
        let (root, request, (mode, store)) = key;
        cx.get::<Drift>(&root.dir.to_path_buf()).await?;
        let outcome = cx.get::<Built>(key).await?;
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        // A crate that the words of `sr test` do not select gives no warning.
        let mut selector = None;
        report(cx, |report| {
            selector = report.tests.as_ref().and_then(|tests| tests.selector.clone())
        });
        let mut skipped: Vec<Skipped> = Vec::new();
        {
            let names = cx.names().read();
            // The cases of one `ui` crate give one line.
            let waiting = (units.waiting.iter())
                .map(|(package, (krate, kind), features)| (package, krate, *kind, &features[..], None));
            let ignored = (units.ignored.iter())
                .map(|(package, set, ignore)| (package, set, CrateKind::Ui, &[][..], Some(ignore)));
            for (package, krate, kind, features, ignore) in waiting.chain(ignored) {
                let own = ((names.text(*package), names.text(*krate), kind.as_str()), None);
                let set = (kind == CrateKind::Ui).then_some(*krate);
                let ids = identities(&units, &names, (*package, set), own);
                if selector.as_ref().is_some_and(|selector| !selector.takes(&ids)) {
                    continue;
                }
                let (package, krate, ignore) = (
                    names.text(*package),
                    names.text(*krate),
                    ignore.map(|ignore| names.text(*ignore)),
                );
                match (skipped.iter_mut()).find(|known| {
                    (&*known.package, &*known.krate, known.kind, known.ignore.as_deref())
                        == (package, krate, kind, ignore)
                }) {
                    Some(known) => known.cases += 1,
                    None => skipped.push(Skipped {
                        package: package.to_owned(),
                        krate: krate.to_owned(),
                        kind,
                        cases: 1,
                        features: features.iter().map(|feature| names.text(*feature).to_owned()).collect(),
                        ignore: ignore.map(str::to_owned),
                    }),
                }
            }
        }
        report(cx, |report| {
            if let Some(tests) = &mut report.tests {
                tests.skipped = skipped;
            }
        });
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let mut exec = executor(cx, (root, request, store), (&units, &lowering)).await?;
        exec.done.clone_from(&outcome.actions);
        run_tests(cx, request, &mut exec, Some(&outcome)).await
    }
}

/// Runs each run unit of `exec`, whose build ended with the outcome `built`. Only the run units start. An instrumented
/// run merges its counter files before its operation ends. The value is the number of run units.
pub(super) async fn run_tests(
    cx: &mut Cx<'_>,
    request: &Request,
    exec: &mut Exec<'_>,
    built: Option<&super::Outcome>,
) -> Result<usize, Failure> {
    exec.built = true;
    omit_ui(cx, exec).await;
    let weights = weights(cx.runtime(), exec, built).await;
    let weights = (&weights.0[..], &weights.1[..], &weights.2[..]);
    let from = ran(cx);
    let mut errors = schedule::run(exec, cx, weights, (false, None)).await;
    errors.extend(refused(cx, from));
    note_sets(cx, exec, from).await;
    if errors.is_empty()
        && let Err(failure) = super::coverage::merge(cx, request, exec).await
    {
        errors.extend(failure);
    }
    errors.extend(exec.end(cx.runtime()).await);
    match errors.is_empty() {
        true => Ok(exec.scheduled.len()),
        false => Err(errors),
    }
}

/// A process that cannot start reports cancellation or the diagnostic of its launch failure.
type LaunchResult<T> = Result<T, Result<Status, Diagnostic>>;

/// A child with incomplete output has no test outcome, even when the kernel reported a successful exit.
fn process_error(program: &Path, error: &std::io::Error) -> Result<Status, Diagnostic> {
    if error
        .get_ref()
        .is_some_and(|cause| cause.is::<process::IncompleteOutput>())
    {
        Ok(Status::CaptureFailed)
    } else {
        Err(unstarted(program, error))
    }
}

/// Memory admission for the processes of one run unit. Each named case has its own peak history.
#[derive(Clone, Copy)]
pub(super) struct TestAdmission<'a> {
    pub(super) dispatch: Option<(&'a Dispatch, Option<&'a Arc<tokio::sync::Semaphore>>)>,
    pub(super) unit: crate::format::admission::Unit,
    pub(super) index: usize,
    pub(super) priority: u64,
    pub(super) waits: &'a std::cell::RefCell<Vec<(usize, Option<crate::format::admission::Wait>)>>,
}

impl TestAdmission<'_> {
    fn room<'a>(&'a self, room: &'a Room, peak: Option<u64>, shares: (usize, usize)) -> CaseMemory<'a> {
        CaseMemory {
            admission: *self,
            room,
            peak,
            shares,
        }
    }

    fn key(&self, name: &str) -> B3 {
        use crate::digest::{Domain, Encoder};
        let mut key = Encoder::new(Domain::Case);
        key.str("test process memory");
        key.digest(&self.unit.key);
        key.str(name);
        key.finish()
    }

    async fn process(&self, token: &Token, stop: &Stop, name: &str, program: &std::path::Path) -> LaunchResult<Token> {
        self.process_key(token, stop, self.key(name), program).await
    }

    async fn process_key(&self, token: &Token, stop: &Stop, key: B3, program: &std::path::Path) -> LaunchResult<Token> {
        let unit = crate::format::admission::Unit { key, ..self.unit };
        let wait = |reason| self.waits.borrow_mut().push((self.index, Some(reason)));
        let token = rt::until(stop.wait(), token.test_process(unit, self.priority, wait))
            .await
            .map_err(|()| Ok(Status::Cancelled))?
            .map_err(|error| Err(unstarted(program, &error)))?;
        self.waits.borrow_mut().push((self.index, None));
        Ok(token)
    }
}

/// The machine grant and the command's local memory allowance for one process.
type PaidCase = (Token, tokio::sync::OwnedSemaphorePermit);

#[derive(Clone, Copy)]
struct CaseMemory<'a> {
    admission: TestAdmission<'a>,
    room: &'a Room,
    peak: Option<u64>,
    shares: (usize, usize),
}

impl CaseMemory<'_> {
    /// The machine grant comes first for every child and every retry. A holder of local bytes can always run.
    async fn place(&self, runtime: &rt::Context, stop: &Stop, child: Token, alone: bool) -> LaunchResult<PaidCase> {
        let bytes = rt::until(stop.wait(), self.room.take(runtime, (self.peak, alone), self.shares))
            .await
            .ok()
            .flatten()
            .ok_or(Ok(Status::Cancelled))?;
        Ok((child, bytes))
    }

    async fn process(
        &self,
        (runtime, stop, token): (&rt::Context, &Stop, &Token),
        name: &str,
        program: &std::path::Path,
        alone: bool,
    ) -> LaunchResult<PaidCase> {
        let child = self.admission.process(token, stop, name, program).await?;
        self.place(runtime, stop, child, alone).await
    }
}

/// The process that needs the next grant of a test run.
#[derive(Clone, Copy)]
pub(super) enum Slots {
    /// Admit the first process of the run. Until the body gets its threads, the run keeps its list order.
    Process,
    /// The body of the run. `None` takes up to the job count. A whole grant waits for all its slots.
    Cases { most: Option<usize>, whole: bool },
}

/// The run gives back its current token before waiting for its next grant.
pub(super) struct Ready {
    pub(super) test: usize,
    pub(super) slots: Slots,
    pub(super) token: Option<Token>,
    pub(super) send: rt::Sender<Grant>,
}

/// What the scheduler gives one request at once: its tokens, and as many units of the cap of the test runs, when the
/// run sets one.
pub(super) struct Grant {
    pub(super) tokens: Vec<Token>,
    pub(super) cap: Option<tokio::sync::OwnedSemaphorePermit>,
    /// The count of the grant: the most tokens that it holds, also after it takes more.
    pub(super) count: usize,
}

/// The cap of the test runs of the run of `cx`: `--test-threads` after `--`, else
/// `RUST_TEST_THREADS`, as the units of one semaphore. `None` for a cap of `jobs` or more, which the job count already
/// sets, for `sr bench`, and for `sr fuzz`.
pub(super) fn cap(cx: &mut Cx<'_>, jobs: usize) -> Option<(usize, Arc<tokio::sync::Semaphore>)> {
    let tests = cx.lent::<super::Report>()?.tests.as_ref()?;
    let libtest = tests.class == Class::Shared && tests.fuzz.is_none();
    let most = threads(&tests.args, &tests.env).filter(|&most| most < jobs && libtest)?;
    Some((most, Arc::new(tokio::sync::Semaphore::new(most))))
}

/// A final file of a run unit, which goes to its place before the run unit starts.
pub(super) struct FinalFile {
    /// Its source, from the root of the store.
    pub(super) source: String,
    /// Its place in `target/`.
    pub(super) path: PathBuf,
    /// A program must exist. A PDB, DWARF package, or Apple debug bundle accompanies it when the linker writes one.
    pub(super) program: bool,
    /// How its place shares its file of the store ([`Store::share`](crate::store::Store::share)): the binary of the run
    /// unit, which only subrosa runs, or a file of the user, such as a binary that a test runs. `None` for a file that
    /// takes a copy: one with no stat in its record.
    pub(super) held: Option<(Stat, Holder)>,
}

/// What a run unit runs, from the plan and the result of each action that it needs. It owns each value,
/// so its run reads no plan.
pub(super) struct Described {
    pub(super) harness: Harness,
    pub(super) package: String,
    pub(super) krate: String,
    pub(super) kind: CrateKind,
    /// The `ui` crate that declares a case.
    pub(super) set: Option<String>,
    /// Its process: its binary, after the runner of its target, or `rustdoc --test` of its doctests. Its variables are
    /// those of an instrumented binary.
    pub(super) spec: ProcessSpec,
    /// The variables, the library directories, and the tools of its program, and the runner of its target.
    pub(super) run: Run,
    /// Each file that goes to its place before it starts.
    pub(super) places: Vec<FinalFile>,
    /// Its binary, at its place in `target/`.
    pub(super) binary: Option<PathBuf>,
    /// The digest of the content of its binary, when a sweep removed it ([`Exec::removed`]).
    pub(super) removed: Option<B3>,
    /// Each test of its libtest binary that a `ui` crate replaces.
    pub(super) replaced: Vec<String>,
    /// The name of its one test, when the plan knows it (see [`RunUnit::name`]).
    pub(super) one: Option<String>,
    /// Its identities, whose own name each case gives (see [`RunUnit::identities`]).
    pub(super) identities: Vec<Owned>,
    /// A compile-fail case: its file, and its run.
    pub(super) case: Option<(String, super::cases::CaseRun)>,
    /// The corpus of a fuzz crate: whether its directory holds an entry, and its inputs (see [`corpora`]).
    pub(super) corpus: Option<(bool, Result<Vec<String>, String>)>,
    /// The directory of the committed corpus of a fuzz crate (see [`corpus`]).
    pub(super) committed: PathBuf,
    /// The file that trybuild reads for the features of its binary: its directory, then its text.
    pub(super) fingerprint: Option<(PathBuf, String)>,
    /// The project of trybuild where a pass case runs: its directory, then its `Cargo.toml`.
    pub(super) project: Option<(PathBuf, String)>,
    /// The scratch directory of a test or a bench crate, which its binary names (`CARGO_TARGET_TMPDIR`).
    pub(super) scratch: Option<PathBuf>,
}

/// Runs `spec`, a process of a run unit, with `token` until `stop`, under the limits of a test case with `case`. Each
/// start of a test binary, of its list, and of `rustdoc --test` goes through this function, but a campaign of `sr
/// fuzz`, which reads the lines of its process while it runs. A process of a draft runs under the tracer of `draft`
/// ([`Draft`]).
async fn executed(
    (runtime, stop, token): (&rt::Context, &Stop, &Token),
    spec: &ProcessSpec,
    (case, draft): (bool, Option<&Draft>),
) -> LaunchResult<process::ProcessResult> {
    let run = async |spec: &ProcessSpec| {
        match case {
            true => process::run_case(runtime, spec, token, stop.wait()).await,
            false => process::run(runtime, spec, token, stop.wait(), |_| {}).await,
        }
        .map_err(|error| process_error(&spec.program, &error))
    };
    let Some(draft) = draft else {
        return run(spec).await;
    };
    let (spec, records) = draft
        .traced(runtime, spec)
        .await
        .map_err(|error| Err(unstarted(&spec.program, &error)))?;
    let result = run(&spec).await;
    draft.read(runtime, &spec).await;
    drop(records);
    result
}

/// Runs `spec` with `token` until `stop`, and gives each case of `tested` what the process gave. Then it runs each case
/// that failed again, up to `retries` times, with the arguments that `again` gives for the cases at that time. A
/// case that passes after it failed passes, and is flaky. A case that fails each time stays failed.
/// A first libtest process that did not end gives no line for a case that its arguments do not select, so the list of
/// `spec` with the arguments `listing` names the cases that they select. A retry runs only cases that they select.
/// Each attempt runs under the trace of `tree` when it holds one ([`start`]), and no list does. A run that verifies a
/// reused pass (`verifying`) also runs whole once more when its first process ended with another status than 0 while no
/// case failed, and then each case takes the outcome of that run. It keeps the output of its first process when a retry
/// follows. `draft` watches each process of a
/// draft. Returns the last process and the longest durations of a process and its tests.
async fn attempts(
    (runtime, stop, token, admission): (&rt::Context, &Stop, &Token, CaseMemory<'_>),
    (spec, listing, draft): (&mut ProcessSpec, &[OsString], Option<&Draft>),
    (tested, mut tree, mut verifying): (&mut Tested, Option<&mut Tree>, Option<&mut Verifying>),
    (retries, again): (u32, impl Fn(&[(String, Case)]) -> Vec<OsString>),
) -> (LaunchResult<process::ProcessResult>, Duration, Duration) {
    let listed = tested.harness != Harness::Custom;
    let total = retries.saturating_add(1);
    let mut longest = Duration::ZERO;
    let mut slowest = Duration::ZERO;
    let mut attempt = 1;
    loop {
        let child = match admission
            .process((runtime, stop, token), "", &spec.program, false)
            .await
        {
            Ok(child) => child,
            Err(status) => return (Err(status), longest, slowest),
        };
        let begun = Instant::now();
        let ran = start((runtime, stop, &child.0), (spec, draft), tree.as_deref_mut()).await;
        drop(child);
        let elapsed = begun.elapsed();
        longest = longest.max(elapsed);
        let result = match ran {
            Ok(result) => result,
            Err(status) => return (Err(status), longest, slowest),
        };
        slowest = slowest.max(result.round_time.unwrap_or(elapsed));
        (tested.leaked, tested.peak) = (tested.leaked | result.leaked, tested.peak.max(observed(&result)));
        tested.cpu = Some((tested.cpu.unwrap_or(0)).saturating_add(crate::sys::rt::micros(result.cpu)));
        // A run of doctests with no case listed takes each case that its lines name.
        let unrun = match tested.cases.is_empty() && tested.harness == Harness::Doctest {
            true => named_cases(&result),
            false => (tested.cases.iter())
                .map(|(name, _)| (name.clone(), Case::Filtered))
                .collect(),
        };
        let mut gave = gave(listed, &tested.krate, unrun, &result);
        // A run that subrosa stopped, or whose output it cannot keep, lists and runs no more.
        let stopped = matches!(result.status, Status::Cancelled | Status::CaptureFailed);
        if attempt == 1 && listed && !stopped && !matches!(result.status, Status::Exited(0 | 101)) {
            let mut list = spec.clone();
            list.args.extend_from_slice(listing);
            let doctests = tested.harness == Harness::Doctest;
            let child = match admission
                .process((runtime, stop, token), "", &list.program, false)
                .await
            {
                Ok(child) => child,
                Err(status) => return (Err(status), longest, slowest),
            };
            let selected = (executed((runtime, stop, &child.0), &list, (false, draft)).await)
                .ok()
                .filter(|result| result.status == Status::Exited(0))
                .and_then(|result| listed_cases(&result.stdout, doctests));
            for (name, case) in gave.iter_mut().filter(|(_, case)| *case == Case::Failed) {
                if selected
                    .as_ref()
                    .is_some_and(|selected| !selected.iter().any(|(known, _)| known == unmarked(name)))
                {
                    *case = Case::Filtered;
                }
            }
        }
        // A run again of a whole process gives each case the outcome of that process.
        if attempt == 1 || verifying.as_ref().is_some_and(|verifying| verifying.ended.is_some()) {
            tested.cases = gave;
        } else {
            for ((name, case), (_, now)) in tested.cases.iter_mut().zip(gave) {
                if *case != Case::Failed || now != Case::Passed {
                    continue;
                }
                *case = Case::Passed;
                tested.flaky.push((name.clone(), attempt, total));
            }
        }
        let failed = tested.cases.iter().any(|(_, case)| *case == Case::Failed);
        let ended = attempt == 1 && verifying.is_some() && !failed && result.status != Status::Exited(0);
        if (!failed && !ended) || attempt == total || stopped {
            return (Ok(result), longest, slowest);
        }
        if let Some(verifying) = verifying.as_deref_mut().filter(|_| attempt == 1) {
            verifying.ended = ended.then_some(result.status);
            verifying.earlier = blobs(runtime, result, verifying.blobs.clone()).await;
        }
        attempt += 1;
        if failed {
            spec.args = again(&tested.cases);
        }
    }
}

/// `tested` with the end of its last process `result`: its status, and its output as blobs of the store. A process
/// that ran longer than `timeout` for each of its tests gives SR5024, which names the table that set it.
async fn ended(
    runtime: &rt::Context,
    tested: &mut Tested,
    result: process::ProcessResult,
    (store, operation): (Store, Option<Arc<Operation>>),
    timeout: Option<(u32, String)>,
) {
    let each = tested.harness == Harness::Doctest || tested.cases.len() > 1;
    tested.status = match (result.status, timeout) {
        (Status::Deadline, Some((timeout, table))) => Err(timed_out(
            &tested.named(),
            (timeout, if each { " for each test" } else { "" }),
            &table,
            "subrosa stopped it, and each test that had not ended failed",
        )),
        (status, _) => Ok(status),
    };
    match blobs(runtime, result, (store, operation)).await {
        Ok([stdout, stderr]) => {
            tested.stdout = stdout;
            tested.stderr = stderr;
        }
        Err(error) => tested.status = Err(error),
    }
}

/// Gives `feed` the line of each case of `tested` that ran, with no time: the cases of a run of one process.
fn lines(feed: &Feed, tested: &Tested) {
    for (name, case) in tested.cases.iter().filter(|(_, case)| *case != Case::Filtered) {
        let flaky = tested.flaky.iter().any(|(flaky, ..)| flaky == name);
        feed.ended(|| tested.suite(), name, outcome(*case, flaky), None);
    }
}

/// The outcome of a case in a line of human output: `flaky` for a case that passed on a retry.
fn outcome(case: Case, flaky: bool) -> &'static str {
    match (case, flaky) {
        (Case::Passed, true) => "flaky",
        (case, _) => case.as_str(),
    }
}

/// SR5024: a run of `named` took longer than `timeout`, which the table `table` of the root sets, with the text `each`
/// for a process of several tests. `stopped` says who stopped it, and what that did to its tests.
fn timed_out(named: &str, (timeout, each): (u32, &str), table: &str, stopped: &str) -> Diagnostic {
    Diagnostic::error(
        "SR5024",
        format!("a run of {named} took longer than its timeout of {timeout} s{each}"),
    )
    .note(stopped)
    .help(format!(
        "raise `timeout` in the `{table}` table of the root `subrosa.toml`, or make the test end sooner"
    ))
}

/// `tested` after the scheduler gave its request no grant: each case failed, and the run is cancelled.
fn cancelled(tested: &mut Tested, listed: bool, started: Instant) {
    tested.status = Ok(Status::Cancelled);
    for (_, case) in &mut tested.cases {
        *case = Case::Failed;
    }
    if !listed {
        tested.cases = vec![(tested.krate.clone(), Case::Failed)];
    }
    tested.duration = rt::elapsed(started);
}

/// The arguments of libtest that run each case of `cases` whose flag holds, by its exact name. With `exact`, the
/// arguments of the run hold `--exact`, and a word of them, of `words`, that names a case selects it too. So `--skip`
/// keeps out each such case that does not run.
fn exactly<'n>(cases: impl Iterator<Item = (&'n String, bool)>, (exact, words): (bool, &[String])) -> Vec<OsString> {
    let mut more: Vec<OsString> = (!exact).then(|| "--exact".into()).into_iter().collect();
    for (name, runs) in cases {
        match runs {
            true => more.push(name.into()),
            false if words.contains(name) => more.extend(["--skip".into(), name.into()]),
            false => {}
        }
    }
    more
}

/// `args` without each `--test-threads` and its value, in each form that [`threads`] reads.
fn without_threads(args: &[OsString]) -> Vec<OsString> {
    let (mut kept, mut args) = (Vec::new(), args.iter());
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--test-threads") => {
                args.next();
            }
            Some(arg) if arg.starts_with("--test-threads=") => {}
            _ => kept.push(arg.clone()),
        }
    }
    kept
}

/// The threads that the arguments `args` or the environment `env` set: `--test-threads`, else `RUST_TEST_THREADS`. A
/// value that is not a number above 0 sets 1.
fn threads(args: &[OsString], env: &[(String, OsString)]) -> Option<usize> {
    let words: Vec<&str> = args.iter().filter_map(|arg| arg.to_str()).collect();
    let given = (words.iter().enumerate()).find_map(|(at, word)| match word.strip_prefix("--test-threads") {
        Some("") => Some(words.get(at + 1).copied().unwrap_or_default()),
        Some(value) => value.strip_prefix('='),
        None => None,
    });
    let given = given.or_else(|| {
        (env.iter())
            .find(|(name, _)| same_variable(name, "RUST_TEST_THREADS"))
            .and_then(|(_, value)| value.to_str())
    })?;
    Some(given.parse().ok().filter(|threads| *threads > 0).unwrap_or(1))
}

/// The output of the process `result` as blobs of the store, in the operation that takes them: its standard output,
/// then its standard error. A stream with no byte has no blob, and so does each stream with no operation.
async fn blobs(
    runtime: &rt::Context,
    result: process::ProcessResult,
    (store, operation): (Store, Option<Arc<Operation>>),
) -> Result<[Option<Blob>; 2], Diagnostic> {
    let Some(operation) = operation else {
        return Ok([None, None]);
    };
    let keep = move || -> std::io::Result<[Option<Blob>; 2]> {
        let blob = |capture: &Capture| -> std::io::Result<Option<Blob>> {
            if capture.bytes() == 0 {
                return Ok(None);
            }
            let (digest, path) = operation.blob(&store, &mut capture.reader()?)?;
            Ok(Some(Blob { digest, path }))
        };
        Ok([blob(&result.stdout)?, blob(&result.stderr)?])
    };
    runtime.blocking(0, keep).await.map_err(|error| store_error(&error))
}

/// Writes the output of the first and of the last fresh process of each pass of `tested` that differed below `dir`, the
/// directory of the profile in `target/`, because a record of a pass keeps no output. `verify-reuse/<suite>/<case>/`
/// holds the files of a case that ran alone, and `verify-reuse/<suite>/` those of a run of one process, whose cases
/// share its processes: `first.stdout`, `first.stderr`, `last.stdout`, and `last.stderr`, each empty for a stream with
/// no output. The directory of an earlier verification goes first. A name is the first 64 characters of the suite or the
/// case, with each one that is no ASCII letter, digit, `-`, `.`, or `_` as `_`, then `-` and 16 hex digits of the BLAKE3
/// of the whole name. So two names that clean to one text, such as `a::b` and `a__b`, keep two directories, and no name
/// passes the 255 bytes of a file name. A failed write below `target/` becomes the status of the run unit with SR5013,
/// and a failed read of a blob of the store with SR5002.
async fn kept(runtime: &rt::Context, dir: &Path, tested: &mut Tested) {
    /// Why the files of a verification were not written: the write of a file or a directory below `target/`, or the
    /// read of a blob of the store.
    enum Unkept {
        Written(PathBuf, std::io::Error),
        Read(std::io::Error),
    }
    let named = |text: &str| -> String {
        let kept = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
        let clean: String = (text.chars().take(64)).map(|c| if kept(c) { c } else { '_' }).collect();
        format!("{clean}-{}", B3::of(text.as_bytes()).hex().digits(16))
    };
    let suite = dir.join("verify-reuse").join(named(&tested.suite()));
    let mut writes: Vec<(PathBuf, Vec<_>)> = Vec::new();
    for verified in &mut tested.verified {
        let Some(differed) = &mut verified.differed else {
            continue;
        };
        let (place, last) = match tested.alone.iter().find(|alone| alone.case == verified.case) {
            Some(alone) => (
                suite.join(named(&tested.cases[verified.case].0)),
                [&alone.stdout, &alone.stderr],
            ),
            None => (suite.clone(), [&tested.stdout, &tested.stderr]),
        };
        differed.outputs = ["first.stdout", "first.stderr", "last.stdout", "last.stderr"]
            .map(|file| place.join(file))
            .into();
        if writes.iter().any(|(written, _)| *written == place) {
            continue;
        }
        let [stdout, stderr] = &differed.first;
        let blobs = [stdout, stderr, last[0], last[1]].map(|blob| blob.as_ref().map(|blob| blob.path.clone()));
        writes.push((place, differed.outputs.iter().cloned().zip(blobs).collect()));
    }
    if writes.is_empty() {
        return;
    }
    let write = move || -> Result<(), Unkept> {
        use crate::sys::fs::At;
        for (place, files) in writes {
            let made = match std::fs::remove_dir_all(&place) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => std::fs::create_dir_all(&place),
            };
            made.map_err(|error| Unkept::Written(place, error))?;
            for (file, blob) in files {
                let mut written = std::fs::File::create(&file).map_err(|error| Unkept::Written(file.clone(), error))?;
                if let Some(blob) = blob {
                    let mut read = std::fs::File::open(&blob).at(&blob).map_err(Unkept::Read)?;
                    std::io::copy(&mut read, &mut written).map_err(|error| Unkept::Written(file, error))?;
                }
            }
        }
        Ok(())
    };
    match runtime.blocking(0, write).await {
        Ok(()) => {}
        Err(Unkept::Written(path, error)) => tested.status = Err(super::bundle::unwritten(&path, &error)),
        Err(Unkept::Read(error)) => tested.status = Err(store_error(&error)),
    }
}

/// Writes the history note of the run `tested` under `key`, over the note `earlier`, and its passes into the note of
/// its `launch`. A run that subrosa stopped, or whose output it cannot keep, records no outcome.
async fn remember(
    runtime: &rt::Context,
    (store, key, launch): (&Store, Option<String>, Option<B3>),
    tested: &mut Tested,
    earlier: Option<&History>,
) {
    let Some(key) = key else { return };
    if matches!(tested.status, Ok(Status::Cancelled | Status::CaptureFailed)) {
        return;
    }
    let history = History::of(tested, launch, earlier);
    // Only a run that started a process has a pass to give. A step that failed gives its key to each of its cases.
    let launch = launch.filter(|_| tested.granted > 0 && history.step.as_ref().is_none_or(Step::serves));
    let (mut lines, mut passes) = (history.cases.iter().peekable(), Vec::new());
    for (at, (name, outcome)) in tested.cases.iter().enumerate() {
        let Some(line) = lines.next_if(|line| line.name == *name) else {
            continue;
        };
        if *outcome == Case::Passed && line.flaky() {
            let decision = tested.decisions.get_mut(at).unwrap_or(&mut tested.decision);
            decision.end((Reason::Flaky, None));
        }
        if launch.is_some() && outcome.ran() && line.serves() {
            passes.push(line.clone());
        }
    }
    let payload = history.bytes();
    let passes = History {
        launch: None,
        cases: passes,
        ..history
    };
    let store = store.clone();
    let saved = runtime
        .blocking(payload.len(), move || {
            if let Some(launch) = launch {
                let mut shared = launched(&store, launch).unwrap_or_default();
                if shared.adopt(launch, passes) {
                    store.write_note(crate::store::Notes::Launch, &launch.to_string(), &shared.bytes());
                }
            }
            let valid = History::read(&payload).is_some();
            store
                .keep_note(crate::store::Notes::History, &key, if valid { &payload } else { &[] })
                .is_ok()
                && valid
        })
        .await;
    if !saved {
        for decision in tested.decisions.iter_mut().chain([&mut tested.decision]) {
            if decision.result == Reason::Eligible {
                decision.result = Reason::Storage;
            }
        }
    }
}

/// The passes of `launch` that a run of any worktree left ([`History`]).
fn launched(store: &Store, launch: B3) -> Option<History> {
    History::read(&store.note(crate::store::Notes::Launch, &launch.to_string())?)
}

/// The history note of each `ui` crate that a run read, by its key, or `None` for a key with no note.
pub(super) type Notes = Mutex<FastMap<String, Option<Vec<u8>>>>;

/// The note of `key` in the history of `store`, read once for each key of `notes`.
async fn noted(runtime: &rt::Context, (store, notes): (&Store, &Notes), key: &str) -> Option<Vec<u8>> {
    if let Some(note) = notes.lock().get(key) {
        return note.clone();
    }
    let (store, owned) = (store.clone(), key.to_owned());
    let note = runtime
        .blocking(0, move || store.note(crate::store::Notes::History, &owned))
        .await;
    let mut notes = notes.lock();
    notes.entry(key.to_owned()).or_insert(note).clone()
}

/// The count of the runs that the `Report` holds, before a run of the scheduler adds its own.
pub(super) fn ran(cx: &mut Cx<'_>) -> usize {
    (cx.lent::<super::Report>().and_then(|report| report.tests.as_ref())).map_or(0, |tests| tests.ran.len())
}

/// SR5038 of each run unit of a draft that ran after the first `from` runs of the `Report`, and that the host refused a
/// write below the saved workspace ([`Tested::refused`]). It is an error of the build, so the draft gets no verdict.
pub(super) fn refused(cx: &mut Cx<'_>, from: usize) -> Vec<Diagnostic> {
    let tests = cx.lent::<super::Report>().and_then(|report| report.tests.as_ref());
    (tests.iter().flat_map(|tests| tests.ran.iter().skip(from)))
        .filter_map(|(_, tested)| tested.refused.clone())
        .collect()
}

/// Binds each original libtest binary to the Subrosa executable that implements its compile-fail comparisons.
async fn ui_binaries(cx: &mut Cx<'_>, exec: &Exec<'_>) -> FastMap<(Sym, Sym, Sym), B3> {
    let mut covered = FastMap::default();
    if exec.units.replaced.is_empty() {
        return covered;
    }
    // An unreadable observer cannot qualify a pass. The normal comparison can still run.
    let Some(observer) = cx
        .get::<crate::engine::inputs::Digest>(&exec.sr)
        .await
        .ok()
        .and_then(|digest| *digest)
    else {
        return covered;
    };
    let mut binaries = FastMap::default();
    for &run in &exec.tests {
        if run.harness(exec.units) == Harness::Libtest {
            let index = run.unit();
            let unit = &exec.units.units[index];
            let digest = exec.done[index]
                .as_ref()
                .and_then(|done| done.artifacts.first())
                .map(|artifact| artifact.1);
            binaries
                .entry((unit.package, (unit.krate, unit.kind), unit.triple))
                .and_modify(|known| *known = None)
                .or_insert(digest);
        }
    }
    let Some(triple) = exec.names.read().get(exec.compilers[0].host.as_bytes()) else {
        return covered;
    };
    for &((package, set), krate, _) in &exec.units.replaced {
        if let Some(Some(binary)) = binaries.get(&(package, krate, triple)) {
            covered.insert((package, set, triple), ui_key(*binary, observer));
        }
    }
    covered
}

/// Binds the comparator evidence to the exact user test binary it replaces.
fn ui_key(coverage: B3, binary: B3) -> B3 {
    let mut key = crate::digest::Encoder::new(crate::digest::Domain::Case);
    key.str("compile-fail harness v1");
    key.digest(&binary);
    key.digest(&coverage);
    key.finish()
}

/// Finds covered passes before the scheduler receives the run units. Missing evidence leaves a case due.
async fn omit_ui(cx: &mut Cx<'_>, exec: &Exec<'_>) {
    if !cx
        .lent::<super::Report>()
        .and_then(|report| report.tests.as_ref())
        .is_some_and(|tests| !tests.case_files.is_empty())
    {
        return;
    }
    let binaries = ui_binaries(cx, exec).await;
    let Some(tests) = cx.lent::<super::Report>().and_then(|report| report.tests.as_ref()) else {
        return;
    };
    let mut eligible: std::collections::BTreeMap<&str, Vec<(usize, B3)>> = std::collections::BTreeMap::new();
    for (test, &run) in exec.tests.iter().enumerate() {
        if run.harness(exec.units) != Harness::Ui {
            continue;
        }
        let unit = &exec.units.units[run.unit()];
        let Some(binary) = unit.set.and_then(|set| binaries.get(&(unit.package, set, unit.triple))) else {
            continue;
        };
        let names = exec.names.read();
        let source = Path::new(names.text(unit.dir)).join(names.text(unit.path));
        if [source.with_extension("stderr"), source].iter().all(|path| {
            let path = crate::sys::fs::slashed(path);
            tests.case_files.binary_search(&path).is_ok()
        }) {
            eligible
                .entry(&exec.scheduled[test].history)
                .or_default()
                .push((test, *binary));
        }
    }
    let runtime = cx.runtime().clone();
    for (key, members) in eligible {
        let note = noted(&runtime, (&exec.store, &exec.notes), key).await;
        let Some(history) = note.as_deref().and_then(History::read) else {
            continue;
        };
        let passes: FastMap<_, _> = history
            .cases
            .into_iter()
            .filter_map(|case| case.covered_key().map(|key| (case.name, key)))
            .collect();
        for (test, binary) in members {
            let unit = exec.tests[test].unit();
            let u = &exec.units.units[unit];
            let (path, case, previous) = {
                let names = exec.names.read();
                let path = names.text(u.path);
                let Some(&previous) = passes.get(path) else { continue };
                (path.to_owned(), exec.case(&names, unit), previous)
            };
            let observed = runtime.blocking(0, move || case.observed()).await;
            if observed.is_some_and(|coverage| ui_key(coverage, binary) == previous) {
                let names = exec.names.read();
                let mut tested = Tested::new(
                    (
                        names.text(u.package).to_owned(),
                        names.text(u.krate).to_owned(),
                        u.kind,
                        u.set.map(|set| names.text(set).to_owned()),
                        Harness::Ui,
                    ),
                    Class::Shared,
                );
                tested.cases.push((path, Case::Omitted));
                drop(names);
                keep(cx, test, tested);
            }
        }
    }
}

/// Writes the history note of each `ui` crate whose cases ran after the first `from` runs of the `Report`: a run of `0`
/// microseconds, then the outcome of each case by its path. A case that did not run keeps its record of the note
/// before. The note holds no time, so it is a function of the outcomes, and a run writes it only when it differs from
/// the note that it read: one read and at most one write for each `ui` crate.
pub(super) async fn note_sets(cx: &mut Cx<'_>, exec: &Exec<'_>, from: usize) {
    let mut sets = std::collections::BTreeMap::<_, std::collections::BTreeMap<_, _>>::new();
    let has_pass = cx
        .lent::<super::Report>()
        .and_then(|report| report.tests.as_ref())
        .is_some_and(|tests| tests.ran.iter().skip(from).any(|(_, run)| run.ui_coverage.is_some()));
    let binaries = if has_pass {
        ui_binaries(cx, exec).await
    } else {
        FastMap::default()
    };
    let tests = cx.lent::<super::Report>().and_then(|report| report.tests.as_ref());
    for (test, tested) in tests.iter().flat_map(|tests| tests.ran.iter().skip(from)) {
        if tested.harness != Harness::Ui {
            continue;
        }
        let key = &exec.scheduled[*test].history;
        let u = &exec.units.units[exec.tests[*test].unit()];
        let coverage = tested.ui_coverage.and_then(|coverage| {
            let binary = binaries.get(&(u.package, u.set?, u.triple))?;
            Some(ui_key(coverage, *binary))
        });
        let cases = tested
            .cases
            .iter()
            .map(|(name, case)| (name.clone(), (*case, coverage)));
        sets.entry(key.as_str()).or_default().extend(cases);
    }
    let runtime = cx.runtime().clone();
    for (key, mut cases) in sets {
        let note = noted(&runtime, (&exec.store, &exec.notes), key).await;
        let earlier = note.as_deref().and_then(History::read).unwrap_or_default();
        for case in &earlier.cases {
            cases.entry(case.name.clone()).or_insert((Case::Filtered, None));
        }
        let history = History {
            cases: History::cases(
                cases.iter().map(|(name, &(case, key))| (name.as_str(), case, key)),
                Some(&earlier),
                Recorded::with_coverage,
            ),
            ..History::default()
        };
        let payload = history.bytes();
        if note.as_deref() == Some(payload.as_slice()) {
            continue;
        }
        let key = key.to_owned();
        let store = exec.store.clone();
        let (key, payload) = runtime
            .blocking(payload.len(), move || {
                store.write_note(crate::store::Notes::History, &key, &payload);
                (key, payload)
            })
            .await;
        // A later run of the scheduler in the command reads the note that this one wrote.
        let mut notes = exec.notes.lock();
        notes.insert(key, Some(payload));
    }
}

impl Exec<'_> {
    /// What the run unit `test` gave: `tested`, with SR5085 in place of its end when it is of another target and did not
    /// start. Only a start shows whether a host runs that target, because its kernel can run it, or a handler there. An
    /// unlinked run unit needs its program from now on.
    pub(super) fn ended(&mut self, test: usize, mut tested: Tested) -> Tested {
        if tested.unlinked {
            self.spared.insert(self.tests[test].unit(), None);
        }
        let started = match &tested.status {
            Err(error) => error.code != "SR5004",
            // The start helper gives 127. rustdoc gives 101 and no case for doctests that do not start.
            Ok(Status::Exited(127)) => false,
            Ok(Status::Exited(101)) => tested.harness != Harness::Doctest || !tested.cases.is_empty(),
            Ok(_) => true,
        };
        if started {
            return tested;
        }
        let (target, runner) = match self.bundled.get(test) {
            Some((_, unit)) => (self.foreign.clone(), unit.runner.as_ref().map(|(program, _)| program)),
            None => {
                let triple = self.units.units[self.tests[test].unit()].triple;
                let runner = self.runners.iter().find(|runner| runner.triple == triple);
                // The tests of a proc macro are of the host, so they take no runner of the target.
                let target = foreign(self.names.read().text(triple));
                (target, runner.map(|runner| &runner.program))
            }
        };
        let Some(target) = target else {
            return tested;
        };
        let (message, help) = match runner {
            Some(runner) => (
                format!("this host cannot start `{runner}`, the runner of the target `{target}`, so no test of it ran"),
                format!(
                    "install that program, give a script a `#!` line, or name another `runner` in `[target.{target}]`"
                ),
            ),
            None => (
                format!("this host has no runner for the target `{target}`, so no test of it ran"),
                format!("name the program that runs its tests: `runner` in `[target.{target}]`"),
            ),
        };
        let mut error = Diagnostic::error("SR5085", message).help(help);
        if let Err(start) = &tested.status {
            error = error.note(&start.message);
        }
        tested.status = Err(error);
        tested
    }
}

/// Records what the run unit `test` gave in the `Report`. An unlinked one starts again and gives nothing yet.
pub(super) fn keep(cx: &mut Cx<'_>, test: usize, tested: Tested) {
    if tested.unlinked {
        return;
    }
    report(cx, |report| {
        if let Some(tests) = &mut report.tests {
            let tested = Arc::new(tested);
            if let Some(feed) = &report.feed {
                feed.suite(test, &tested, tests.verify_reuse);
            }
            tests.ran.push((test, tested));
        }
    });
}
