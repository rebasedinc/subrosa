//! Build time analysis from the event log. Reports the critical path, slowest actions, waits
//! and their reasons, token use, and hits. `sr query timings` reads the newest workspace log. Builds with `--trace`
//! export action runs on their token lanes.

use crate::format::events::{End, Kind, Log, Wait};

/// The most actions in the list of the slowest.
const SLOWEST: usize = 10;

/// Where the time of one build went.
#[derive(Debug, PartialEq, Eq)]
pub struct Timings {
    /// The log of the build.
    pub log: Log,
    /// The time of its last event: microseconds since it started.
    pub wall: u64,
    /// The number of actions that ran, that took an earlier result, that failed, and that were skipped.
    pub ends: [usize; 4],
    /// The same for the run units of the build.
    pub runs: [usize; 4],
    /// The chain of the action that ended last: each action after the action that it needs that ended last, from the
    /// first.
    pub critical: Vec<Step>,
    /// The actions whose processes ran longest, with that time, longest first. At most 10. Each one with metadata also
    /// has the microseconds that its process ran after the metadata was ready: its code generation.
    pub slowest: Vec<(u32, u64, Option<u64>)>,
    /// The waits for each reason, in `Wait` order.
    pub waits: [Waits; 8],
    /// The microseconds that each token that ran an action held one, from its start to its end.
    pub tokens: Vec<u64>,
}

/// An action of the critical path.
#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    /// The action, by its index in the plan.
    pub action: u32,
    /// Microseconds from the time it was ready to its start, or to its end when it did not start.
    pub wait: u64,
    /// Microseconds from its start to its end, or to its wait for a producer.
    pub run: u64,
}

/// The waits for one thing.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Waits {
    /// The number of waits.
    pub count: usize,
    /// Microseconds, in all.
    pub total: u64,
    /// The longest wait: its action and its microseconds.
    pub longest: Option<(u32, u64)>,
}

/// An action's last attempt on a token. A wait returns the token before another attempt can start.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    /// The action, by its index in the plan.
    pub action: u32,
    /// The token, from 0: the lowest that was free at the start.
    pub token: usize,
    /// Microseconds from the start of the build to the start of the run.
    pub start: u64,
    /// Microseconds from the start of the build to the end of the run: the end of the action, or its wait for a
    /// producer.
    pub end: u64,
    /// How the action ended.
    pub how: End,
}

/// What one action did, in microseconds since the build started.
#[derive(Clone, Copy, Debug, Default)]
struct Times {
    ready: Option<u64>,
    start: Option<u64>,
    /// When the metadata of its compile was ready.
    metadata: Option<u64>,
    /// When it waited for a producer, after its start.
    parked: Option<u64>,
    end: Option<u64>,
}

impl Timings {
    /// Where the time of the build of `log` went.
    #[must_use]
    pub fn of(log: Log) -> Self {
        let mut times = vec![Times::default(); log.actions.len()];
        let mut waiting: Vec<Option<(usize, u64)>> = vec![None; log.actions.len()];
        let (mut waits, mut ends, mut slowest) = (<[Waits; 8]>::default(), [[0; 4]; 2], Vec::new());
        for event in &log.events {
            let index = event.action as usize;
            if let Some((reason, since)) = waiting[index].take() {
                let waited = event.at - since;
                let waits = &mut waits[reason];
                waits.count += 1;
                waits.total = waits.total.saturating_add(waited);
                if waits.longest.is_none_or(|(_, longest)| waited > longest) {
                    waits.longest = Some((event.action, waited));
                }
            }
            let times = &mut times[index];
            match event.kind {
                Kind::Wait(Wait::Producer) => {
                    times.parked = Some(event.at);
                    waiting[index] = Some((Wait::Producer as usize, event.at));
                }
                Kind::Wait(wait) => {
                    times.ready.get_or_insert(event.at);
                    waiting[index] = Some((wait as usize, event.at));
                }
                Kind::Start => times.start = Some(event.at),
                Kind::Metadata => times.metadata = Some(event.at),
                Kind::End(how, duration) => {
                    times.end = Some(event.at);
                    ends[usize::from(index >= log.planned())][how as usize] += 1;
                    if matches!(how, End::Ran | End::Failed) {
                        let front = times
                            .start
                            .zip(times.metadata)
                            .map(|(start, ready)| ready.saturating_sub(start));
                        let at = slowest.partition_point(|&(action, time, _)| {
                            time > duration || time == duration && action <= event.action
                        });
                        if at < SLOWEST {
                            if slowest.len() == SLOWEST {
                                slowest.pop();
                            }
                            slowest.insert(
                                at,
                                (
                                    event.action,
                                    duration,
                                    front.map(|front| duration.saturating_sub(front)),
                                ),
                            );
                        }
                    }
                }
            }
        }
        let mut tokens: Vec<u64> = Vec::new();
        for run in runs(&log) {
            if tokens.len() <= run.token {
                tokens.resize(run.token + 1, 0);
            }
            tokens[run.token] = tokens[run.token].saturating_add(run.end - run.start);
        }
        Self {
            wall: log.events.last().map_or(0, |event| event.at),
            ends: ends[0],
            runs: ends[1],
            critical: critical(&log, &times),
            slowest,
            waits,
            tokens,
            log,
        }
    }
}

/// The last attempt of each action, on the lowest token that was free at its start.
/// A wait after the start ends the attempt and frees its token.
#[must_use]
pub fn runs(log: &Log) -> Vec<Run> {
    // The token and the start of each run, and its end once it waits again.
    let mut held: Vec<Option<(usize, u64, Option<u64>)>> = vec![None; log.actions.len()];
    let mut free: Vec<bool> = Vec::new();
    let mut runs = Vec::new();
    for event in &log.events {
        let index = event.action as usize;
        match event.kind {
            Kind::Start => {
                let token = free.iter().position(|&free| free).unwrap_or_else(|| {
                    free.push(true);
                    free.len() - 1
                });
                free[token] = false;
                if let Some((before, _, None)) = held[index].replace((token, event.at, None)) {
                    free[before] = true;
                }
            }
            Kind::Wait(_) => {
                if let Some((token, _, end @ None)) = &mut held[index] {
                    free[*token] = true;
                    *end = Some(event.at);
                }
            }
            Kind::End(how, _) => {
                if let Some((token, start, end)) = held[index].take() {
                    if end.is_none() {
                        free[token] = true;
                    }
                    runs.push(Run {
                        action: event.action,
                        token,
                        start,
                        end: end.unwrap_or(event.at),
                        how,
                    });
                }
            }
            Kind::Metadata => {}
        }
    }
    runs
}

/// The chain of the action that ended last, from the first. Each action before an action is the one that it needs that
/// ended last. An action is in the chain once, also when the needs of a log go round.
fn critical(log: &Log, times: &[Times]) -> Vec<Step> {
    let last = (log.events.iter().rev()).find(|event| matches!(event.kind, Kind::End(..)));
    let mut next = last.map(|event| event.action);
    let mut chain = Vec::new();
    let mut seen = vec![false; times.len()];
    while let Some(action) = next.filter(|&action| !seen[action as usize]) {
        seen[action as usize] = true;
        let Times {
            ready,
            start,
            parked,
            end,
            ..
        } = times[action as usize];
        let end = end.unwrap_or_default();
        chain.push(Step {
            action,
            wait: start.unwrap_or(end).saturating_sub(ready.unwrap_or(end)),
            // A run that waits for a producer ends at that wait, and the producer comes before it in the chain.
            run: start.map_or(0, |start| parked.unwrap_or(end).saturating_sub(start)),
        });
        next = (log.actions[action as usize].needs.iter())
            .filter(|&&need| times[need as usize].end.is_some())
            .max_by_key(|&&need| times[need as usize].end)
            .copied();
    }
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests;
