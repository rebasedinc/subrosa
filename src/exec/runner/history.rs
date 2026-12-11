//! The history of a run unit: the outcome and the time of each case in its last runs.

use super::{Case, Harness, Tested, units, unmarked};
use crate::{
    digest::B3,
    exec::reuse::Origin,
    model::{
        Interner,
        hash::{FastMap, FastSet},
    },
    plan::Units,
    store::Store,
};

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

/// Whether the history note of each key of `keys` in `store` marks a case that SR5072 names. A key with no note that
/// validates marks no case.
pub(crate) fn shared_marks(store: &Store, keys: &[String]) -> Vec<bool> {
    let marked = |key: &String| {
        let note = store.note(crate::store::Notes::History, key);
        (note.and_then(|note| History::read(&note))).is_some_and(|history| history.cases.iter().any(|case| case.shared))
    };
    keys.iter().map(marked).collect()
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

/// The history note of a run unit: its last run, the step of its last run of one process, then the record of each case.
#[derive(Debug, Default)]
pub struct History {
    /// The microseconds of the last run from its grant to its end: the wall time of its processes.
    pub(super) micros: u64,
    /// The peak footprint in bytes of the one process of a run of one process, when the host observed it.
    pub(super) peak: Option<u64>,
    /// The CPU microseconds of the processes of a run of one process. So its next run asks for the tokens that it used.
    pub(super) cpu: Option<u64>,
    /// The tokens of the grant of a run of one process.
    pub(super) grant: Option<u64>,
    /// The last run of one process whose trace keyed its process tree.
    pub(super) step: Option<Step>,
    /// The record of each case, in the order of the run.
    pub(super) cases: Vec<Recorded>,
}

/// The last run of one process of a run unit, as one step with zero or more cases: the doctests of a library, a custom
/// harness, or a libtest binary of a group with `process = "shared"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Step {
    /// The full key of its process tree.
    key: B3,
    /// The seed of the entropy of its last process.
    pub(super) seed: Option<u64>,
    /// Whether it failed: its last process did not exit with 0, or a case failed.
    pub(super) failed: bool,
    /// Whether it is flaky: a case failed, then passed on a retry, or the step had two outcomes for one key.
    flaky: bool,
}

impl Step {
    /// Whether it is the pass `origin` with no flaky mark, and with `--seed` the seed `seed`.
    pub(super) fn is(&self, origin: &Origin, seed: Option<u64>) -> bool {
        !self.failed && !self.flaky && self.key == origin.key && seed.is_none_or(|seed| self.seed == Some(seed))
    }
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
    micros: Option<u64>,
    /// The highest peak footprint in bytes of its processes, when the host observed it.
    peak: Option<u64>,
    /// The full result key of its last run: the first key, then the digests of the observed inputs and the values
    /// of the read variables. With the first key alone, a changed input that changes the outcome reads as two outcomes
    /// for one key, which marks the case flaky.
    key: Option<B3>,
    /// The seed of the entropy of its last run.
    pub(super) seed: Option<u64>,
    /// Whether it ran on the grant of its run (`true`) or on a grant of its group (`false`), when it ran in processes of
    /// its own.
    own: Option<bool>,
    /// Whether it failed in a process of its own and passed in one process with the other cases of its binary (SR5072).
    /// A later run that does not run the binary in one process keeps the mark while the case fails alone.
    shared: bool,
}

impl Recorded {
    /// Whether it is the line of the pass `origin` with no flaky mark: it holds the key of the pass, and with `--seed`
    /// the seed `seed`.
    pub(super) fn is(&self, origin: &Origin, seed: Option<u64>) -> bool {
        !self.flaky && self.key == Some(origin.key) && seed.is_none_or(|seed| self.seed == Some(seed))
    }
}

/// Whether the pass `origin` took less time than `timeout`, the timeout of now: a pass that took longer would fail now.
pub(super) fn within(origin: &Origin, timeout: Option<(u32, Option<usize>)>) -> bool {
    timeout.is_none_or(|(seconds, _)| origin.micros < u64::from(seconds) * 1_000_000)
}

impl Recorded {
    /// Only a completed pass with coverage can stand for a case.
    pub(super) fn covered_key(&self) -> Option<B3> {
        self.key
            .filter(|_| self.outcome == Case::Passed && !self.flaky && !self.shared)
    }

    /// Records the coverage of this comparison and preserves a known flaky outcome for the same inputs.
    pub(super) fn with_coverage(key: Option<B3>, mut record: Self, earlier: Option<&Self>) -> Self {
        record.key = key;
        record.flaky = earlier.is_some_and(|case| key.is_some() && case.key == key && case.flaky);
        record
    }
}

impl History {
    /// The note of the run `tested`, over the note `earlier` ([`History::cases`]). A case that ran in processes of its
    /// own gives their time, their peak, its grant, and the full key and the seed of its run. A case of a run of
    /// one process gives the full key and the seed of its process tree, and the run gives its step: that key, that
    /// seed, and whether it failed. A case or a step is flaky when a case failed, then passed on a retry, or when its
    /// key is that of its earlier record, and that record is flaky or holds another outcome: two outcomes for one key.
    /// A new key starts with no mark. A case that SR5072 names takes its mark, and keeps it while it fails alone in a
    /// run that did not run its binary in one process. A reused case keeps its earlier line whole.
    pub(super) fn of(tested: &Tested, earlier: Option<&History>) -> Self {
        let each = tested.harness == Harness::Libtest && !tested.shared_process;
        let reports = tested
            .reports()
            .enumerate()
            .map(|(at, report)| (report.name, report.outcome, (at, report)));
        let cases = Self::cases(reports, earlier, |(at, report), recorded, before| {
            if let Some(before) = before.filter(|_| report.origin.is_some()) {
                return Recorded {
                    name: recorded.name,
                    ..*before
                };
            }
            let alone = report.alone.filter(|_| each);
            let (key, seed) = match each {
                true => (
                    alone.and_then(|alone| alone.key),
                    alone.and_then(|alone| Some(alone.entropy?.seed)),
                ),
                false => (tested.tree.0, tested.tree.1.map(|entropy| entropy.seed)),
            };
            let twice = before.is_some_and(|before| {
                key.is_some() && before.key == key && (before.flaky || before.outcome != recorded.outcome)
            });
            let kept = before.is_some_and(|before| before.shared) && each && !tested.probe_shared;
            Recorded {
                flaky: twice || tested.flaky.iter().any(|(flaky, ..)| *flaky == recorded.name),
                micros: alone.map(|alone| alone.duration),
                peak: alone.and_then(|alone| alone.peak),
                key,
                seed,
                own: alone.map(|alone| alone.own),
                shared: tested.shared_passes.contains(&at) || (kept && recorded.outcome == Case::Failed),
                ..recorded
            }
        });
        // A run of one process with no grant started no process: its step stood for it. So it keeps the times of its
        // last run, which weigh it, and its step.
        let last = earlier.filter(|_| !each && tested.granted == 0);
        let step = |key| {
            let failed = tested.failed();
            let before = earlier.and_then(|earlier| earlier.step).filter(|step| step.key == key);
            Step {
                key,
                seed: tested.tree.1.map(|entropy| entropy.seed),
                failed,
                flaky: !tested.flaky.is_empty() || before.is_some_and(|step| step.flaky || step.failed != failed),
            }
        };
        Self {
            micros: last.map_or(tested.granted, |last| last.micros),
            peak: last.map_or(tested.peak, |last| last.peak),
            cpu: last.map_or(tested.cpu, |last| last.cpu),
            grant: last.map_or(tested.grant, |last| last.grant),
            step: match last {
                Some(last) => last.step,
                None => tested.tree.0.filter(|_| !each).map(step),
            },
            cases,
        }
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
                Case::Filtered | Case::Unstarted | Case::Omitted => Some(Recorded {
                    name: name.to_owned(),
                    ..**known.get(unmarked(name))?
                }),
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

    /// The payload of the note, version 4 of the area. Each integer is little-endian, and each field has one size. A
    /// value that does not exist is zero bytes, and its flag is clear, so each note has one spelling. The header is 77
    /// bytes: the flags (`u8`: bit 0 a peak, 1 a CPU time, 2 a grant, 3 a step, 4 a seed of the step, 5 a failed
    /// step, 6 a flaky step), the microseconds, the peak, the CPU, and the grant (`u64` each), the key of the step (32
    /// bytes), its seed (`u64`), and the count of cases (`u32`). Each case is 62 bytes and its name: its outcome (`u8`:
    /// 0 passed, 1 failed, 2 ignored), its flags (`u8`: bit 0 flaky, 1 a time, 2 a peak, 3 a key, 4 a seed, 5 a known
    /// grant, 6 the grant of its run, 7 the mark of SR5072), its microseconds and its peak (`u64` each), its key (32
    /// bytes), its seed (`u64`), the length of its name (`u32`), then its name in UTF-8.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        let names = self.cases.iter().map(|case| CASE + case.name.len()).sum::<usize>();
        let mut bytes = Vec::with_capacity(HEADER + names);
        let step = self.step.as_ref();
        let flags = [
            (self.peak.is_some(), PEAK),
            (self.cpu.is_some(), CPU),
            (self.grant.is_some(), GRANT),
            (step.is_some(), STEP),
            (step.is_some_and(|step| step.seed.is_some()), STEP_SEED),
            (step.is_some_and(|step| step.failed), STEP_FAILED),
            (step.is_some_and(|step| step.flaky), STEP_FLAKY),
        ];
        bytes.push(flagged(&flags));
        for value in [Some(self.micros), self.peak, self.cpu, self.grant] {
            bytes.extend_from_slice(&value.unwrap_or(0).to_le_bytes());
        }
        bytes.extend_from_slice(step.map_or(&[0; 32], |step| step.key.as_bytes()));
        bytes.extend_from_slice(&step.and_then(|step| step.seed).unwrap_or(0).to_le_bytes());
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
            bytes.extend_from_slice(case.key.as_ref().map_or(&[0; 32], |key| key.as_bytes()));
            bytes.extend_from_slice(&case.seed.unwrap_or(0).to_le_bytes());
            bytes.extend_from_slice(&u32::try_from(case.name.len()).unwrap_or(u32::MAX).to_le_bytes());
            bytes.extend_from_slice(case.name.as_bytes());
        }
        bytes
    }

    /// The note of `payload` ([`History::bytes`]). `None` when it does not validate: a field past its end, a flag out
    /// of its set or an own grant with no grant, a value with a clear flag that is not zero, a step value with no step,
    /// an outcome out of its set, an empty name or a name that is not UTF-8, a second record of one name, or bytes
    /// after the last case.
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
        let grant = value(rest, flags & GRANT != 0)?;
        let key = digest(rest, flags & STEP != 0)?;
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
        let count = u32::from_le_bytes(field(rest)?);
        let (mut cases, mut names) = (Vec::new(), FastSet::default());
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
            let key = digest(rest, flags & KEY != 0)?;
            let seed = value(rest, flags & SEED != 0)?;
            let length = usize::try_from(u32::from_le_bytes(field(rest)?)).ok()?;
            let (name, tail) = rest.split_at_checked(length)?;
            *rest = tail;
            let name = std::str::from_utf8(name).ok().filter(|name| !name.is_empty())?;
            if !names.insert(name) {
                return None;
            }
            cases.push(Recorded {
                name: name.to_owned(),
                outcome,
                flaky: flags & FLAKY != 0,
                micros,
                peak,
                key,
                seed,
                own: (flags & GRANTED != 0).then_some(flags & OWN != 0),
                shared: flags & SHARED != 0,
            });
        }
        rest.is_empty().then_some(Self {
            micros,
            peak,
            cpu,
            grant,
            step,
            cases,
        })
    }

    /// Whether the last outcome of its step or of a case is a failure.
    fn failed(&self) -> bool {
        self.step.is_some_and(|step| step.failed) || self.cases.iter().any(|case| case.outcome == Case::Failed)
    }

    /// The weight of its run unit: the microseconds of the longest case that ran on the grant
    /// of its run, else of the run, as for a run of one process.
    pub(super) fn weight(&self) -> u64 {
        let own = self.cases.iter().filter(|case| case.own == Some(true));
        own.filter_map(|case| case.micros).max().unwrap_or(self.micros)
    }

    /// The microseconds and the peak of each case of `cases` in the note, by its place, each `None` with no record.
    pub(super) fn records(&self, cases: &[(String, Case)]) -> Vec<(Option<u64>, Option<u64>)> {
        let known: FastMap<&str, (Option<u64>, Option<u64>)> = (self.cases.iter())
            .map(|case| (case.name.as_str(), (case.micros, case.peak)))
            .collect();
        (cases.iter())
            .map(|(name, _)| known.get(name.as_str()).copied().unwrap_or_default())
            .collect()
    }
}

/// The bytes of the header of a note, and of a case before its name ([`History::bytes`]).
const HEADER: usize = 77;
const CASE: usize = 62;

/// The flags of the header of a note: which of its values exist, and the outcome of its step.
const PEAK: u8 = 1;
const CPU: u8 = 1 << 1;
const GRANT: u8 = 1 << 2;
const STEP: u8 = 1 << 3;
const STEP_SEED: u8 = 1 << 4;
const STEP_FAILED: u8 = 1 << 5;
const STEP_FLAKY: u8 = 1 << 6;
const HEADER_FLAGS: u8 = PEAK | CPU | GRANT | STEP | STEP_SEED | STEP_FAILED | STEP_FLAKY;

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

/// The digest of the next 32 bytes of `rest` when `set`. A digest whose flag is clear is 32 zero bytes: `Some(None)`.
fn digest(rest: &mut &[u8], set: bool) -> Option<Option<B3>> {
    let bytes = field::<32>(rest)?;
    match set {
        true => Some(Some(B3::from_bytes(bytes))),
        false => (bytes == [0; 32]).then_some(None),
    }
}
