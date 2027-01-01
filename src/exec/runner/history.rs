//! The history of a run unit: the outcome and the time of each case in its last runs.

use super::{Case, Harness, Tested, units, unmarked};
use crate::{
    digest::B3,
    exec::{
        Outcome,
        reuse::{self, Decision, Key, Reason},
    },
    model::{
        Interner,
        hash::{FastMap, FastSet},
    },
    plan::Units,
    store::{self, Notes, Store},
};
use std::path::PathBuf;

/// The key of the history note of each run unit of `plan`, in the order of [`units`], with the index of its unit
/// (see [`RunUnit::history`](super::RunUnit::history)). `workspace` is the workspace ID of the root.
pub(crate) fn histories(plan: &Units, names: &Interner, workspace: &str) -> Vec<(usize, String)> {
    (units(plan).into_iter())
        .map(|run_unit| (run_unit.unit(), run_unit.history(plan, names, workspace)))
        .collect()
}

/// The microseconds of the last recorded run of the run unit of each history note that `keys` names, and whether a
/// case of that run failed. `None` for a run unit with no record. It reads the store.
pub(crate) fn last_runs(store: &Store, keys: &[String]) -> Vec<Option<(u64, bool)>> {
    recorded(store, keys, |history| history.micros)
}

/// What `of` gives of the history note of each key of `keys` in `store`, and whether a case of its last run failed.
/// `None` for a key with no note that validates.
pub(super) fn recorded(store: &Store, keys: &[String], of: fn(&History) -> u64) -> Vec<Option<(u64, bool)>> {
    let last = |key: &String| {
        let history = History::read(&store.note(crate::store::Notes::History, key)?)?;
        Some((of(&history), history.failed()))
    };
    keys.iter().map(last).collect()
}

/// A test program of a build, with what shows whether the next CI job needs its file ([`Program::unneeded`]).
#[derive(Debug)]
pub(crate) struct Program {
    /// Its output directory, and the name of its file there.
    pub(crate) dir: PathBuf,
    file: String,
    /// The keys that the record of its result can have.
    keys: [B3; 2],
    history: String,
    store: Store,
}

/// Each test program of `built`, the build of `plan` in `store`. A `ui` case and a fuzz crate give none, and so does a
/// unit that `built` does not hold, because `plan` can be newer.
pub(crate) fn programs(
    (plan, names): (&Units, &Interner),
    (store, workspace): (&Store, &str),
    built: &Outcome,
) -> Vec<Program> {
    (units(plan).into_iter())
        .filter(|unit| matches!(unit.harness(plan), Harness::Libtest | Harness::Custom))
        .filter_map(|unit| {
            let done = built.actions.get(unit.unit())?.as_ref()?;
            if done.run || done.unit != plan.units[unit.unit()].id {
                return None;
            }
            let key = store::key(&done.invocation, &done.observed);
            Some(Program {
                dir: store.path(&done.dir),
                file: done.artifacts.first()?.0.clone(),
                keys: [key, store::local(&key, workspace)],
                history: unit.history(plan, names, workspace),
                store: store.clone(),
            })
        })
        .collect()
}

impl Program {
    /// The record of its result, when each of its tests has a pass that the next CI job can reuse. The passes key the
    /// content of the program, so its digest stays in a note ([`Notes::Program`]). A program that a job linked again
    /// after an earlier sweep has that note, and it stays: a test there had no pass. `named` says that a variable names
    /// this job ([`reuse::stands`]).
    pub(crate) fn unneeded(&self, named: bool) -> Option<PathBuf> {
        let store = &self.store;
        let key = self.keys.iter().find(|key| store.result_path(key).exists())?;
        let noted = store.note(Notes::Program, &key.to_string()).is_some();
        let file = self.dir.join(&self.file);
        if file.exists() {
            let history = History::read(&store.note(Notes::History, &self.history)?)?;
            if noted || !history.passes()?.iter().all(|pass| reuse::stands(store, pass, named)) {
                return None;
            }
            let digest = crate::sys::fs::digest(&file).ok()?;
            store
                .keep_note(Notes::Program, &key.to_string(), digest.as_bytes())
                .ok()?;
        } else if !noted {
            return None;
        }
        Some(store.result_path(key))
    }
}

/// The history note of a run unit: its last run, the step of its last run of one process, then the record of each case.
/// A second note in the same form holds the last passes of one launch of a run unit in any worktree. A run of that
/// launch takes from it what its own note lacks. So a new worktree, a merge, and a return to an earlier branch find
/// each pass.
#[derive(Debug, Default)]
pub struct History {
    /// The launch of each key of the note. None when a run left out a case that has a key of another launch.
    pub(super) launch: Option<B3>,
    /// The microseconds of the last run from its grant to its end: the wall time of its processes.
    pub(super) micros: u64,
    /// The peak footprint in bytes of the one process of a run of one process, when the host observed it.
    pub(super) peak: Option<u64>,
    /// The CPU microseconds of the processes of a run of one process. So its next run asks for the tokens that it used.
    pub(super) cpu: Option<u64>,
    /// The last shared process with a result or a reason that prevented one.
    pub(super) step: Option<Step>,
    /// The record of each case, in the order of the run.
    pub(super) cases: Vec<Recorded>,
}

/// The last run of one process of a run unit, as one step with zero or more cases: the doctests of a library, a custom
/// harness, or a libtest binary of a group with `process = "shared"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Step {
    /// The result or the launch of its process tree.
    key: Key,
    /// The seed of the entropy of its last process ([`Entropy::kept`](super::Entropy)).
    pub(super) seed: Option<u64>,
    /// Whether it failed: its last process did not exit with 0, or a case failed.
    pub(super) failed: bool,
    /// Whether it is flaky: a case failed, then passed on a retry, or the step had two outcomes for one key.
    flaky: bool,
}

impl Step {
    /// A shared process needs one clean step and matching case records.
    pub(super) fn candidate(&self, seed: Option<u64>) -> Result<Key, Reason> {
        candidate(Some(&self.key), self.failed, self.flaky, self.seed, seed)
    }

    /// Whether another run of its launch can take it.
    pub(super) fn serves(&self) -> bool {
        !self.failed && !self.flaky
    }
}

fn candidate(
    key: Option<&Key>,
    failed: bool,
    flaky: bool,
    saved: Option<u64>,
    seed: Option<u64>,
) -> Result<Key, Reason> {
    if flaky {
        return Err(Reason::Flaky);
    }
    if failed {
        return Err(Reason::Failure);
    }
    let key = key.ok_or(Reason::NoResult)?;
    // A run that took no random data has no seed, and stands for each one.
    if matches!(key, Key::Saved(_)) && seed.zip(saved).is_some_and(|(seed, saved)| seed != saved) {
        return Err(Reason::Seed);
    }
    Ok(key.clone())
}

/// The record of one case in a [`History`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Recorded {
    pub(super) name: String,
    /// Its last outcome: [`Case::Passed`], [`Case::Failed`], or [`Case::Ignored`].
    pub(super) outcome: Case,
    /// Whether it is flaky: it failed, then passed on a retry of its run, or it had two outcomes for one `key`.
    flaky: bool,
    /// The microseconds of its processes, each attempt, when it ran in processes of its own.
    pub(super) micros: Option<u64>,
    /// The highest peak footprint in bytes of its processes, when the host observed it.
    pub(super) peak: Option<u64>,
    /// Only a saved result binds observed inputs. A launch alone cannot establish flakiness or coverage.
    key: Option<Key>,
    /// The seed of the entropy of its last run ([`Entropy::kept`](super::Entropy)).
    pub(super) seed: Option<u64>,
    /// Whether it ran on the grant of its run (`true`) or on a grant of its group (`false`), when it ran in processes of
    /// its own.
    own: Option<bool>,
    /// The last run compared this failure with a passing pair. This flag never authorizes an edit.
    shared: bool,
}

impl Recorded {
    /// A pass of one process cannot stand for a case that now runs alone, or the reverse.
    pub(super) fn candidate(&self, seed: Option<u64>, alone: bool) -> Result<Key, Reason> {
        if alone != self.ran_alone() {
            return Err(Reason::Shared);
        }
        if alone && self.outcome == Case::Ignored {
            return Err(Reason::Ignored);
        }
        candidate(
            self.key.as_ref(),
            self.outcome == Case::Failed,
            self.flaky,
            self.seed,
            seed,
        )
    }

    /// Whether another run of its launch can take it: it holds a key, and no failure and no flaky outcome.
    pub(super) fn serves(&self) -> bool {
        self.key.is_some() && self.outcome != Case::Failed && !self.flaky && !self.shared
    }

    pub(super) fn ran_alone(&self) -> bool {
        self.own.is_some()
    }

    pub(super) fn flaky(&self) -> bool {
        self.flaky
    }

    /// Whether a run after this one makes the case flaky: it gave another outcome for the same result `key`, or this run
    /// was flaky for it.
    pub(super) fn unsteady(&self, key: Option<&Key>, outcome: Case) -> bool {
        matches!(key, Some(Key::Saved(_))) && self.key.as_ref() == key && (self.flaky || self.outcome != outcome)
    }

    /// Only a completed pass with coverage can stand for a case.
    pub(super) fn covered_key(&self) -> Option<B3> {
        match self.key {
            Some(Key::Saved(key)) if self.outcome == Case::Passed && !self.flaky && !self.shared => Some(key),
            _ => None,
        }
    }

    /// Records the coverage of this comparison and preserves a known flaky outcome for the same inputs.
    pub(super) fn with_coverage(key: Option<B3>, mut record: Self, earlier: Option<&Self>) -> Self {
        record.key = key.map(Key::Saved);
        record.flaky = earlier.is_some_and(|case| key.is_some() && case.key == record.key && case.flaky);
        record
    }
}

/// The order assigns the persisted reason codes 1 through 7. Observation and storage faults give no evidence.
const UNSAVED: [Reason; 7] = [
    Reason::Child,
    Reason::Network,
    Reason::Write,
    Reason::Leak,
    Reason::Incomplete,
    Reason::Drift,
    Reason::Recent,
];

/// What a case that ran alone leaves for its next run: the `key` of its result, or why it has none. An untraced pass
/// keeps the evidence that justified the skip.
pub(super) fn left(key: Option<B3>, outcome: Case, decision: &Decision, before: Option<&Recorded>) -> Option<Key> {
    let old = before.filter(|line| line.ran_alone()).and_then(|line| line.key.clone());
    if outcome == Case::Passed && decision.execution == Reason::Untraced {
        return old;
    }
    evidence(key, decision, old)
}

/// Keep the last cause even when two consecutive traces failed to save a result for different reasons.
fn evidence(key: Option<B3>, decision: &Decision, earlier: Option<Key>) -> Option<Key> {
    if let Some(key) = key {
        return Some(Key::Saved(key));
    }
    let first = decision.launch?;
    let repeated = matches!(earlier, Some(Key::Launch { first: was, .. }) if was == first);
    UNSAVED.contains(&decision.result).then(|| Key::Launch {
        first,
        why: (decision.result, decision.cause.clone()),
        repeated,
    })
}

impl History {
    /// A reused case keeps its earlier line for the same key. An imported pass supplies its own key.
    /// A shared process gives its key and seed to each case and to its step.
    /// Only a retry or different outcomes for one full result key can mark a case flaky.
    /// An untraced pass keeps the evidence that justified the skip. A failure clears that evidence.
    /// A run that can reuse no pass names no `launch`, and leaves no key.
    pub(super) fn of(tested: &Tested, launch: Option<B3>, earlier: Option<&History>) -> Self {
        let each = tested.each_alone();
        let noted = earlier.and_then(|history| history.launch);
        let whole = tested.cases.iter().all(|(_, case)| case.ran());
        let launch = launch.or(noted).filter(|launch| whole || noted == Some(*launch));
        let reports = tested
            .reports()
            .enumerate()
            .map(|(at, (report, alone))| (report.name, report.outcome, (at, report, alone)));
        let previous = earlier.and_then(|history| history.step.clone());
        let before = || previous.as_ref().map(|step| step.key.clone());
        let tree = if each {
            None
        } else if !tested.failed() && tested.decision.execution == Reason::Untraced {
            before()
        } else {
            evidence(tested.tree.0, &tested.decision, before())
        };
        let cases = Self::cases(reports, earlier, |(at, report, alone), recorded, before| {
            if let Some(origin) = report.origin {
                let key = Some(Key::Saved(origin.key));
                if let Some(before) = before.filter(|line| line.key == key) {
                    return Recorded {
                        name: recorded.name,
                        key,
                        ..*before
                    };
                }
                // A signed pass has no local process. Keep its isolation and time without charging a local grant.
                return Recorded {
                    key,
                    own: each.then_some(false),
                    micros: each.then_some(origin.micros),
                    ..recorded
                };
            }
            let alone = alone.filter(|_| each);
            let key = if each {
                left(
                    alone.and_then(|alone| alone.key),
                    report.outcome,
                    report.decision,
                    before,
                )
            } else {
                tree.clone()
            };
            let seed = if each {
                alone.and_then(|alone| alone.entropy)
            } else {
                tested.tree.1
            }
            .and_then(|entropy| entropy.kept(recorded.outcome == Case::Failed));
            let twice = before.is_some_and(|before| before.unsteady(key.as_ref(), recorded.outcome));
            Recorded {
                flaky: twice || tested.flaky.iter().any(|(flaky, ..)| *flaky == recorded.name),
                micros: alone.map(|alone| alone.duration),
                peak: alone.and_then(|alone| alone.peak),
                key,
                seed,
                own: alone.map(|alone| alone.own),
                shared: tested.comparison.is_some_and(|(_, failed)| at == failed),
                ..recorded
            }
        });
        // A run with no grant started no process: its passes stood for it. So it keeps the times of its last run, which
        // weigh it, and its step. An empty inventory has no pass.
        let last = earlier.filter(|_| tested.granted == 0 && !(each && tested.cases.is_empty()));
        let step = |key| {
            let failed = tested.failed();
            let before = (previous.as_ref()).filter(|step| matches!(key, Key::Saved(_)) && step.key == key);
            Step {
                flaky: !tested.flaky.is_empty() || before.is_some_and(|step| step.flaky || step.failed != failed),
                key,
                seed: tested.tree.1.and_then(|entropy| entropy.kept(failed)),
                failed,
            }
        };
        Self {
            launch,
            micros: last.map_or(tested.granted, |last| last.micros),
            peak: last.map_or(tested.peak, |last| last.peak),
            cpu: last.map_or(tested.cpu, |last| last.cpu),
            step: match last {
                Some(_) if tested.tree.0.is_none() => previous,
                None if !each && !tested.failed() && tested.decision.execution == Reason::Untraced => previous,
                _ => tree.map(step),
            },
            cases,
        }
    }

    /// Whether the step decides for `launch`, so no run of another worktree does: it failed, or it is of that launch. A
    /// failure with no trace leaves no step.
    pub(super) fn step_stands(&self, launch: B3) -> bool {
        self.failed() || self.step.is_some() && self.launch == Some(launch)
    }

    /// The cases whose line decides for `launch`, as a step does. A harness that ignores a case leaves no key.
    pub(super) fn standing(&self, launch: B3) -> FastSet<&str> {
        let own = self.launch == Some(launch);
        (self.cases.iter())
            .filter(|line| line.outcome == Case::Failed || own && (line.key.is_some() || line.outcome == Case::Ignored))
            .map(|line| unmarked(&line.name))
            .collect()
    }

    /// Takes the passes of `other`, the note of `launch`: a step with each of its cases, else each case that no line
    /// here decides. Whether it took one.
    pub(super) fn adopt(&mut self, launch: B3, mut other: Self) -> bool {
        let tree = other.step.is_some();
        if !tree {
            let standing = self.standing(launch);
            other.cases.retain(|line| !standing.contains(unmarked(&line.name)));
        }
        if !tree && other.cases.is_empty() {
            return false;
        }
        // The cases of a step are those of its run, so no older pass stays beside them.
        let taken: FastSet<&str> = other.cases.iter().map(|line| unmarked(&line.name)).collect();
        (self.cases).retain(|line| !taken.contains(unmarked(&line.name)) && (!tree || line.outcome == Case::Failed));
        other.cases.append(&mut self.cases);
        if tree {
            *self = Self {
                launch: self.launch,
                ..other
            };
        } else {
            self.cases = other.cases;
        }
        true
    }

    /// The record of each case of `cases`, over the note `earlier`. A case that ran gives what `ran` makes of its place,
    /// of its outcome alone, and of its record of `earlier`. A case that the run filtered, or that did not start, keeps
    /// its record of `earlier`, found by its name without the mark of a doctest. A case that left the inventory leaves
    /// the note.
    pub(super) fn cases<'a, T>(
        cases: impl Iterator<Item = (&'a str, Case, T)>,
        earlier: Option<&History>,
        ran: impl Fn(T, Recorded, Option<&Recorded>) -> Recorded,
    ) -> Vec<Recorded> {
        // The first record of each name, as a search of `earlier` in order finds it.
        let mut known: FastMap<&str, &Recorded> = FastMap::default();
        for recorded in earlier.iter().flat_map(|earlier| &earlier.cases) {
            known.entry(unmarked(&recorded.name)).or_insert(recorded);
        }
        cases
            .filter_map(|(name, case, details)| match case {
                Case::Filtered | Case::Unstarted | Case::Omitted => {
                    let before = *known.get(unmarked(name))?;
                    Some(Recorded {
                        name: name.to_owned(),
                        key: before.key.clone(),
                        ..*before
                    })
                }
                outcome => {
                    let recorded = Recorded {
                        name: name.to_owned(),
                        outcome,
                        flaky: false,
                        micros: None,
                        peak: None,
                        key: None,
                        seed: None,
                        own: None,
                        shared: false,
                    };
                    Some(ran(details, recorded, known.get(unmarked(name)).copied()))
                }
            })
            .collect()
    }

    /// The payload of the note, version 7 of the area. Each integer is little-endian, and each field has one size. A
    /// value that does not exist is zero bytes, and its flag is clear, so each note has one spelling. The header is 102
    /// bytes: the flags (`u8`: bit 0 a peak, 1 a CPU time, 2 a step, 3 a seed of the step, 4 a failed step, 5 a flaky
    /// step), the microseconds, the peak, and the CPU (`u64` each), the key of the step (33 bytes), its seed (`u64`),
    /// the launch (32 bytes, zero for none), and the count of cases (`u32`). Each case is 63 bytes and its name: its
    /// outcome (`u8`: 0 passed, 1 failed, 2 ignored), its flags (`u8`: bit 0 flaky, 1 a time, 2 a peak, 3 a key, 4 a
    /// seed, 5 a known grant, 6 the grant of its run, 7 the mark of SR5072), its microseconds and its peak (`u64`
    /// each), its key (33 bytes), its seed (`u64`), the length of its name (`u32`), then its name in UTF-8.
    /// Each key has a tag (`u8`) and a 32-byte digest. Zero identifies a saved result or an absent key.
    /// For a launch, bits 0 through 6 identify why the last pass saved no result.
    /// Bit 7 marks two consecutive passes without results. The digest of a launch then has the length of the cause
    /// (`u32`), and the cause in UTF-8. The length is 0 when the trace named none.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        let names = self.cases.iter().map(|case| CASE + case.name.len()).sum::<usize>();
        let mut bytes = Vec::with_capacity(HEADER + names);
        let step = self.step.as_ref();
        let flags = [
            (self.peak.is_some(), PEAK),
            (self.cpu.is_some(), CPU),
            (step.is_some(), STEP),
            (step.is_some_and(|step| step.seed.is_some()), STEP_SEED),
            (step.is_some_and(|step| step.failed), STEP_FAILED),
            (step.is_some_and(|step| step.flaky), STEP_FLAKY),
        ];
        bytes.push(flagged(&flags));
        for value in [Some(self.micros), self.peak, self.cpu] {
            bytes.extend_from_slice(&value.unwrap_or(0).to_le_bytes());
        }
        write_key(&mut bytes, step.map(|step| &step.key));
        bytes.extend_from_slice(&step.and_then(|step| step.seed).unwrap_or(0).to_le_bytes());
        bytes.extend_from_slice(self.launch.unwrap_or(NONE).as_bytes());
        // A count past `u32` reads back as no note, so the note is not written.
        bytes.extend_from_slice(&u32::try_from(self.cases.len()).unwrap_or(u32::MAX).to_le_bytes());
        for case in &self.cases {
            // A note holds no filtered or unstarted case, and no such note reads back, so none is written.
            bytes.push(match case.outcome {
                Case::Passed => 0,
                Case::Failed => 1,
                Case::Ignored => 2,
                Case::Filtered => 3,
                Case::Unstarted => 4,
                Case::Omitted => 5,
            });
            let flags = [
                (case.flaky, FLAKY),
                (case.micros.is_some(), MICROS),
                (case.peak.is_some(), CASE_PEAK),
                (case.key.is_some(), KEY),
                (case.seed.is_some(), SEED),
                (case.own.is_some(), GRANTED),
                (case.own == Some(true), OWN),
                (case.shared, SHARED),
            ];
            bytes.push(flagged(&flags));
            for value in [case.micros, case.peak] {
                bytes.extend_from_slice(&value.unwrap_or(0).to_le_bytes());
            }
            write_key(&mut bytes, case.key.as_ref());
            bytes.extend_from_slice(&case.seed.unwrap_or(0).to_le_bytes());
            write_text(&mut bytes, &case.name);
        }
        bytes
    }

    /// The note of `payload` ([`History::bytes`]). `None` when it does not validate: a field past its end, a flag out
    /// of its set or an own grant with no grant, a value with a clear flag that is not zero, a step value with no step,
    /// an outcome out of its set, an empty name or a name that is not UTF-8, two records of one name that differ, or
    /// bytes after the last case.
    #[must_use]
    pub fn read(payload: &[u8]) -> Option<Self> {
        let rest = &mut &payload[..];
        let flags = field::<1>(rest)?[0];
        if flags & !HEADER_FLAGS != 0 {
            return None;
        }
        let micros = u64::from_le_bytes(field(rest)?);
        let peak = value(rest, flags & PEAK != 0)?;
        let cpu = value(rest, flags & CPU != 0)?;
        let key = read_key(rest, flags & STEP != 0)?;
        if matches!(key, Some(Key::Launch { .. })) && flags & (STEP_FAILED | STEP_FLAKY) != 0 {
            return None;
        }
        let seed = value(rest, flags & STEP_SEED != 0)?;
        let step = match key {
            Some(key) => Some(Step {
                key,
                seed,
                failed: flags & STEP_FAILED != 0,
                flaky: flags & STEP_FLAKY != 0,
            }),
            None if flags & (STEP_SEED | STEP_FAILED | STEP_FLAKY) == 0 => None,
            None => return None,
        };
        let launch = Some(B3::from_bytes(field(rest)?)).filter(|launch| *launch != NONE);
        let count = u32::from_le_bytes(field(rest)?);
        let (mut cases, mut names) = (Vec::<Recorded>::new(), FastMap::default());
        for _ in 0..count {
            let [outcome, flags] = field(rest)?;
            let outcome = match outcome {
                0 => Case::Passed,
                1 => Case::Failed,
                2 => Case::Ignored,
                _ => return None,
            };
            if flags & OWN != 0 && flags & GRANTED == 0 {
                return None;
            }
            let micros = value(rest, flags & MICROS != 0)?;
            let peak = value(rest, flags & CASE_PEAK != 0)?;
            let key = read_key(rest, flags & KEY != 0)?;
            if matches!(key, Some(Key::Launch { .. })) && (outcome == Case::Failed || flags & (FLAKY | SHARED) != 0) {
                return None;
            }
            let seed = value(rest, flags & SEED != 0)?;
            let name = text(rest).filter(|name| !name.is_empty())?;
            let case = Recorded {
                name: name.to_owned(),
                outcome,
                flaky: flags & FLAKY != 0,
                micros,
                peak,
                key,
                seed,
                own: (flags & GRANTED != 0).then_some(flags & OWN != 0),
                shared: flags & SHARED != 0,
            };
            if names.insert(name, cases.len()).is_some_and(|at| cases[at] != case) {
                return None;
            }
            cases.push(case);
        }
        rest.is_empty().then_some(Self {
            launch,
            micros,
            peak,
            cpu,
            step,
            cases,
        })
    }

    /// The results that can stand for its cases in the next run of the same program. `None` when a case has none.
    fn passes(&self) -> Option<Vec<B3>> {
        let step = self.step.iter().map(|step| step.candidate(None));
        let cases = self.cases.iter().map(|case| case.candidate(None, self.step.is_none()));
        (step.chain(cases))
            .map(|key| match key {
                Ok(Key::Saved(key)) => Some(key),
                _ => None,
            })
            .collect()
    }

    /// Whether the last outcome of its step or of a case is a failure.
    fn failed(&self) -> bool {
        self.step.as_ref().is_some_and(|step| step.failed) || self.cases.iter().any(|case| case.outcome == Case::Failed)
    }

    /// The weight of its run unit: the microseconds of the longest case that ran on the grant
    /// of its run, else of the run, as for a run of one process.
    pub(super) fn weight(&self) -> u64 {
        let own = self.cases.iter().filter(|case| case.own == Some(true));
        own.filter_map(|case| case.micros).max().unwrap_or(self.micros)
    }
}

/// The bytes of the header of a note, and of a case before its name ([`History::bytes`]).
const HEADER: usize = 102;
const CASE: usize = 63;

/// The launch of a note with none.
const NONE: B3 = B3::from_bytes([0; 32]);

/// The flags of the header of a note: which of its values exist, and the outcome of its step.
const PEAK: u8 = 1;
const CPU: u8 = 1 << 1;
const STEP: u8 = 1 << 2;
const STEP_SEED: u8 = 1 << 3;
const STEP_FAILED: u8 = 1 << 4;
const STEP_FLAKY: u8 = 1 << 5;
const HEADER_FLAGS: u8 = PEAK | CPU | STEP | STEP_SEED | STEP_FAILED | STEP_FLAKY;

/// The flags of a case: its flaky mark, which of its values exist, whether it ran on the grant of its run, and its
/// mark of SR5072.
const FLAKY: u8 = 1;
const MICROS: u8 = 1 << 1;
const CASE_PEAK: u8 = 1 << 2;
const KEY: u8 = 1 << 3;
const SEED: u8 = 1 << 4;
const GRANTED: u8 = 1 << 5;
const OWN: u8 = 1 << 6;
const SHARED: u8 = 1 << 7;

/// The byte of each flag of `flags` that holds.
fn flagged(flags: &[(bool, u8)]) -> u8 {
    (flags.iter().filter(|(set, _)| *set)).fold(0, |byte, (_, flag)| byte | flag)
}

/// The next `N` bytes of `rest`, which then starts after them.
fn field<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
    let (field, tail) = rest.split_first_chunk::<N>()?;
    *rest = tail;
    Some(*field)
}

/// The `u64` of the next 8 bytes of `rest` when `set`. A value whose flag is clear is 8 zero bytes: `Some(None)`.
fn value(rest: &mut &[u8], set: bool) -> Option<Option<u64>> {
    let value = u64::from_le_bytes(field(rest)?);
    match set {
        true => Some(Some(value)),
        false => (value == 0).then_some(None),
    }
}

/// The text of the length in the next 4 bytes of `rest`, which then starts after it.
fn text<'n>(rest: &mut &'n [u8]) -> Option<&'n str> {
    let length = usize::try_from(u32::from_le_bytes(field(rest)?)).ok()?;
    let (text, tail) = rest.split_at_checked(length)?;
    *rest = tail;
    std::str::from_utf8(text).ok()
}

fn write_text(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend_from_slice(&u32::try_from(text.len()).unwrap_or(u32::MAX).to_le_bytes());
    bytes.extend_from_slice(text.as_bytes());
}

fn write_key(bytes: &mut Vec<u8>, key: Option<&Key>) {
    match key {
        None => bytes.extend_from_slice(&[0; 33]),
        Some(Key::Saved(key)) => {
            bytes.push(0);
            bytes.extend_from_slice(key.as_bytes());
        }
        Some(Key::Launch {
            first,
            why: (reason, cause),
            repeated,
        }) => {
            let at = UNSAVED.iter().position(|unsaved| unsaved == reason);
            let at = at.expect("an unsaved launch has a known reason");
            let code = u8::try_from(at + 1).expect("the reason fits in seven bits");
            bytes.push(code | (u8::from(*repeated) << 7));
            bytes.extend_from_slice(first.as_bytes());
            write_text(bytes, cause.as_deref().unwrap_or_default());
        }
    }
}

fn read_key(rest: &mut &[u8], set: bool) -> Option<Option<Key>> {
    let [tag] = field(rest)?;
    let bytes = field::<32>(rest)?;
    if !set {
        return (tag == 0 && bytes == [0; 32]).then_some(None);
    }
    let first = B3::from_bytes(bytes);
    Some(Some(if tag == 0 {
        Key::Saved(first)
    } else {
        let reason = *UNSAVED.get(usize::from((tag & 127).checked_sub(1)?))?;
        let cause = Some(text(rest)?).filter(|cause| !cause.is_empty());
        Key::Launch {
            first,
            why: (reason, cause.map(Into::into)),
            repeated: tag & 128 != 0,
        }
    }))
}
