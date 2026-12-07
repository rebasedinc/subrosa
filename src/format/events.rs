//! Build event log. Holds each action's crate, dependencies, state changes, and reason for
//! running.
//!
//! A log is the magic, a version byte, then a body in the state encoding:
//!
//! | Field | Encoding |
//! | --- | --- |
//! | magic, `sr-events` | 9 bytes |
//! | format version, 9 | 1 byte |
//! | operation ID | string |
//! | generation | varint |
//! | tokens of the build | varint |
//! | names | count, then each crate name once |
//! | actions | count, then for each one: the index of its name, then the count and the index of each action it needs |
//! | run units | count: the last actions, which run tests |
//! | events | count, then for each one: its time, its action, its kind, and the duration of an end |
//! | reasons | count, then for each one: its action, its kind, and the text of the input, but for kinds 0, 5, and 7 |
//!
//! A time is the microseconds since the build started. Event kinds use one byte. Waits use lane 0, token 1, producer 7,
//! claim 10, memory 11, pressure 12, exclusive 13, or CPU 14. Start uses 2, and ready compile metadata uses 8. Ends use
//! ran 3, reused 4, failed 5, or skipped 6. Reason kinds use one byte: no earlier result 0, file 1, variable 2, feature
//! 3, flag 4, toolchain 5, input-crate output 6, a removed set input 7, an earlier untracked run 8 with its reason as
//! text, or an answer of subrosa 9 with its query. The sequence of an event is its place in the log. The reader rejects
//! each log that the writer does not write, so a log that reads writes back to the same bytes.

use super::state::{Decoder, Writer};

const MAGIC: &[u8] = b"sr-events";
const VERSION: u8 = 9;

/// One change of the state of an action. Its sequence is its place among the events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    /// Microseconds since the build started.
    pub at: u64,
    /// The action, by its index in the log (`Log::actions`).
    pub action: u32,
    /// What happened.
    pub kind: Kind,
}

/// What happened to an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// It waits: for the engine lane, which keys it, or for a token, which runs it.
    Wait(Wait),
    /// Its process started.
    Start,
    /// The `.rmeta` of its compile is ready: the front end of rustc ended, and its code generation goes on.
    Metadata,
    /// It ended: how, and the microseconds that its process ran.
    End(End, u64),
}

/// What an action waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The engine lane, which keys it. Each action that becomes ready waits for it.
    Lane,
    /// A token. Only an action that must run waits for one.
    Token,
    /// A producer that released it with its metadata, before the action can publish. It holds no token.
    Producer,
    /// Invocation-claim capacity or another holder's publication. It holds no CPU token.
    Claim,
    /// The CPU slots of the machine are all held: each root of the user shares them through the admission service.
    Cpu,
    /// The action's memory estimate does not fit the shared machine budget.
    Memory,
    /// Live host memory pressure withholds new work.
    Pressure,
    /// A benchmark holds the machine or waits for it to drain.
    Exclusive,
}

impl Wait {
    /// The reason of a wait in an event record.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Lane => "lane",
            Self::Token => "token",
            Self::Producer => "producer",
            Self::Claim => "claim",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Pressure => "pressure",
            Self::Exclusive => "exclusive",
        }
    }
}

/// How an action ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Its process ran and published.
    Ran,
    /// It took an earlier result of its key.
    Reused,
    /// Its process failed.
    Failed,
    /// An action that it needs failed, or `--fail-fast` stopped it.
    Skipped,
}

impl End {
    /// The reason of an end in an event record.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Ran => "ran",
            Self::Reused => "reused",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

/// Why an action must run: the input that changed since its earlier result in the workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// It has no earlier result: a new crate, or a crate in a new context.
    New,
    /// A file that it read, by its observed path.
    File(String),
    /// A variable that it read or that its invocation sets, by name.
    Variable(String),
    /// A feature that it takes or gave up, by name.
    Feature(String),
    /// An argument of rustc.
    Flag(String),
    /// The toolchain.
    Toolchain,
    /// The output of a crate that it reads, by the name of the crate.
    Output(String),
    /// An input of an observed set that the store no longer holds.
    Inputs,
    /// Its earlier run was not tracked, for this reason.
    Impure(String),
    /// An answer of subrosa to its build-time code, by its query.
    Answer(String),
}

impl Why {
    /// The reason in a record, and the input that it names.
    #[must_use]
    pub fn reason(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::New => ("new", None),
            Self::File(path) => ("file", Some(path)),
            Self::Variable(name) => ("variable", Some(name)),
            Self::Feature(name) => ("feature", Some(name)),
            Self::Flag(flag) => ("flag", Some(flag)),
            Self::Toolchain => ("toolchain", None),
            Self::Output(name) => ("output", Some(name)),
            Self::Inputs => ("inputs", None),
            Self::Impure(reason) => ("impure", Some(reason)),
            Self::Answer(query) => ("answer", Some(query)),
        }
    }
}

/// The event log of one build.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Log {
    /// The ID of the operation that ran the build.
    pub operation: String,
    /// The generation of the operation: one for each build of `sr watch`, else 1.
    pub generation: u64,
    /// The tokens of the build (the machine key `jobs`).
    pub tokens: u32,
    /// Each crate name, once.
    pub names: Vec<String>,
    /// Each action that the build runs, in plan order, then each run unit.
    pub actions: Vec<Action>,
    /// The number of run units: the last entries of `actions`.
    pub tests: u32,
    /// Each event, in order.
    pub events: Vec<Event>,
    /// Why each action that must run runs, by its place in the log.
    pub reasons: Vec<(u32, Why)>,
}

/// A node of the log of a build: an action that the build runs, a step of `sr doc`, or a run unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    /// The index of the name of its crate.
    pub name: u32,
    /// The index of each action that it needs.
    pub needs: Vec<u32>,
}

impl Log {
    /// The number of nodes before the run units: each action that the build runs, and each step of `sr doc`.
    #[must_use]
    pub fn planned(&self) -> usize {
        self.actions.len() - self.tests as usize
    }

    /// The crate of `action`.
    #[must_use]
    pub fn name(&self, action: u32) -> &str {
        let name = self.actions[action as usize].name;
        &self.names[name as usize]
    }
}

/// The bytes of `log`.
#[must_use]
pub fn write(log: &Log) -> Vec<u8> {
    let mut w = Writer::into(MAGIC.to_vec());
    w.u8(VERSION);
    w.str(&log.operation);
    w.u64(log.generation);
    w.u32(log.tokens);
    w.seq(&log.names, |w, name| w.str(name));
    w.seq(&log.actions, |w, action| {
        w.u32(action.name);
        w.seq(&action.needs, |w, &need| w.u32(need));
    });
    w.u32(log.tests);
    w.seq(&log.events, |w, event| {
        w.u64(event.at);
        w.u32(event.action);
        match event.kind {
            Kind::Wait(Wait::Lane) => w.u8(0),
            Kind::Wait(Wait::Token) => w.u8(1),
            Kind::Wait(Wait::Producer) => w.u8(7),
            Kind::Wait(Wait::Claim) => w.u8(10),
            Kind::Wait(Wait::Memory) => w.u8(11),
            Kind::Wait(Wait::Pressure) => w.u8(12),
            Kind::Wait(Wait::Exclusive) => w.u8(13),
            Kind::Wait(Wait::Cpu) => w.u8(14),
            Kind::Start => w.u8(2),
            Kind::Metadata => w.u8(8),
            Kind::End(end, duration) => {
                w.u8(match end {
                    End::Ran => 3,
                    End::Reused => 4,
                    End::Failed => 5,
                    End::Skipped => 6,
                });
                w.u64(duration);
            }
        }
    });
    w.seq(&log.reasons, |w, (action, why)| {
        w.u32(*action);
        let (kind, input) = match why {
            Why::New => (0, None),
            Why::File(path) => (1, Some(path)),
            Why::Variable(name) => (2, Some(name)),
            Why::Feature(name) => (3, Some(name)),
            Why::Flag(flag) => (4, Some(flag)),
            Why::Toolchain => (5, None),
            Why::Output(name) => (6, Some(name)),
            Why::Inputs => (7, None),
            Why::Impure(reason) => (8, Some(reason)),
            Why::Answer(query) => (9, Some(query)),
        };
        w.u8(kind);
        if let Some(input) = input {
            w.str(input);
        }
    });
    w.finish()
}

/// The number of the log whose file is named `name`. A log is named by its number in the `events` directory of its
/// workspace. Each other file there is the mark of a build that has not reached its log, or a log that a build writes.
#[must_use]
pub fn number(name: &std::ffi::OsStr) -> Option<u64> {
    name.to_str()?.parse().ok()
}

/// Reads a log. Returns `None` for incorrect magic or version, indexes outside tables, unknown kinds, decreasing
/// event times, or trailing bytes.
#[must_use]
pub fn read(bytes: &[u8]) -> Option<Log> {
    let mut d = Decoder::new(bytes.strip_prefix(MAGIC)?.strip_prefix(&[VERSION])?);
    let operation = d.str()?.to_owned();
    let generation = d.u64()?;
    let tokens = d.u32()?;
    let names = d.seq(|d| d.str().map(str::to_owned))?;
    let actions = d.seq(|d| {
        let name = d.u32().filter(|&name| (name as usize) < names.len())?;
        let needs = d.seq(Decoder::u32)?;
        Some(Action { name, needs })
    })?;
    let count = actions.len();
    let tests = d.u32().filter(|&tests| tests as usize <= count)?;
    let mut last = 0;
    let events = d.seq(|d| {
        let at = d.u64().filter(|&at| at >= last)?;
        last = at;
        let action = d.u32().filter(|&action| (action as usize) < count)?;
        let kind = match d.u8()? {
            0 => Kind::Wait(Wait::Lane),
            1 => Kind::Wait(Wait::Token),
            2 => Kind::Start,
            3 => Kind::End(End::Ran, d.u64()?),
            4 => Kind::End(End::Reused, d.u64()?),
            5 => Kind::End(End::Failed, d.u64()?),
            6 => Kind::End(End::Skipped, d.u64()?),
            7 => Kind::Wait(Wait::Producer),
            8 => Kind::Metadata,
            10 => Kind::Wait(Wait::Claim),
            11 => Kind::Wait(Wait::Memory),
            12 => Kind::Wait(Wait::Pressure),
            13 => Kind::Wait(Wait::Exclusive),
            14 => Kind::Wait(Wait::Cpu),
            _ => return None,
        };
        Some(Event { at, action, kind })
    })?;
    let reasons = d.seq(|d| {
        let action = d.u32().filter(|&action| (action as usize) < count)?;
        let kind = d.u8()?;
        let mut text = || d.str().map(str::to_owned);
        let why = match kind {
            0 => Why::New,
            1 => Why::File(text()?),
            2 => Why::Variable(text()?),
            3 => Why::Feature(text()?),
            4 => Why::Flag(text()?),
            5 => Why::Toolchain,
            6 => Why::Output(text()?),
            7 => Why::Inputs,
            8 => Why::Impure(text()?),
            9 => Why::Answer(text()?),
            _ => return None,
        };
        Some((action, why))
    })?;
    let needs_known = actions
        .iter()
        .all(|action| action.needs.iter().all(|&need| (need as usize) < count));
    (needs_known && d.rest().is_empty()).then_some(Log {
        operation,
        generation,
        tokens,
        names,
        actions,
        tests,
        events,
        reasons,
    })
}

#[cfg(test)]
mod tests;
