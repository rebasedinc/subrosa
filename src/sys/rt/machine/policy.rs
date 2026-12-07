//! The machine queue. The driver supplies memory availability and native slot ownership.

use crate::format::admission::{Class, Decision, Demand, HISTORY, Limit, Measure, Sample, Wait};

use super::QUANTUM;

/// A request belongs to one connection, even when another connection reuses its request number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub(super) client: usize,
    pub(super) request: u64,
}

#[derive(Debug)]
struct Queued {
    key: Key,
    demand: Demand,
    /// The estimate before the action capacity limits it.
    estimate: u64,
    /// The enforced limit of the root that asks, and its action capacity.
    limits: Vec<Limit>,
    capacity: u64,
    before: u64,
    sequence: u64,
}

impl Queued {
    /// The bytes that this request reserves. An estimate from history above the capacity takes the capacity, and the
    /// request runs alone. An explicit demand keeps its bytes, so a demand above the capacity fails.
    fn memory(&self) -> u64 {
        self.estimate.min(self.capacity.max(self.demand.memory))
    }

    /// Whether this request runs alone: its bytes reach the capacity, so they never fit beside the credits of live
    /// runtimes.
    fn alone(&self) -> bool {
        self.memory() >= self.capacity
    }

    /// The bytes that must be free at this decision. A request at capacity may take less on an idle machine.
    /// An explicit demand below capacity still sets its minimum.
    fn needed(&self, idle: bool) -> u64 {
        if !idle || !self.alone() {
            self.memory()
        } else if self.demand.memory < self.capacity {
            self.demand.memory
        } else {
            0
        }
    }
}

/// The bytes that new grants can take: under the host ceiling, and under each live limit of a root.
#[derive(Debug, Default)]
pub(super) struct Room {
    pub(super) host: u64,
    /// Each live limit of a root, and the bytes free under it.
    pub(super) limits: Vec<(Limit, u64)>,
}

impl Room {
    /// The bytes available under every controller of this root and the host.
    fn free(&self, limits: &[Limit]) -> u64 {
        self.limits
            .iter()
            .filter(|(scope, _)| limits.iter().any(|&limit| scope.covers(limit)))
            .fold(self.host, |free, &(_, under)| free.min(under))
    }

    /// Debits each controller that accounts for this grant.
    pub(super) fn take(&mut self, limits: &[Limit], bytes: u64) {
        self.host = self.host.saturating_sub(bytes);
        for (scope, under) in &mut self.limits {
            if limits.iter().any(|&limit| scope.covers(limit)) {
                *under = under.saturating_sub(bytes);
            }
        }
    }
}

/// One selected request, before the driver commits its memory reservation.
#[derive(Debug)]
pub(super) struct Grant {
    pub(super) key: Key,
    pub(super) slots: Vec<u16>,
    pub(super) memory: u64,
    /// The enforced limit of the root that asks.
    pub(super) limits: Vec<Limit>,
    fair: bool,
}

#[derive(Debug)]
struct Active {
    key: Key,
    slots: Vec<u16>,
    exclusive: bool,
}

/// One owner of admission order and slot assignment. A grant holds its slots until release.
#[derive(Debug)]
pub(super) struct Policy {
    used: Vec<bool>,
    foreign: Vec<bool>,
    pending: Vec<Queued>,
    active: Vec<Active>,
    history: Vec<Sample>,
    grants: u64,
    last_fair: u64,
    sequence: u64,
    interactive: u8,
    /// The action capacity of a root with no enforced limit.
    capacity: u64,
}

impl Policy {
    /// Whether a queued request waits for a CPU slot only: `free_memory` holds its bytes, and no benchmark runs.
    /// Optional work then takes no slot, and gives back each permit that it can.
    pub(super) fn contended(&self, room: &Room) -> bool {
        self.waits(room, false)
            .any(|(_, decision)| decision.reason == Wait::Cpu)
    }

    /// Optional work takes only a slot that no queued request waits for. A request that waits for memory, or for the
    /// whole machine, cannot use a free slot now, so it withholds none. An optional grant ends with its
    /// action. So it delays no request that waits for an idle machine.
    pub(super) fn spare(&self, room: &Room) -> usize {
        if self.contended(room) || self.active.iter().any(|active| active.exclusive) {
            return 0;
        }
        self.used
            .iter()
            .zip(&self.foreign)
            .filter(|&(used, foreign)| !used && !foreign)
            .count()
    }

    pub(super) fn waiting(&self, key: Key) -> bool {
        self.pending.iter().any(|queued| queued.key == key)
    }
    pub(super) fn new(cores: usize, foreign: Vec<bool>, history: Vec<Sample>, capacity: u64) -> Self {
        Self {
            used: vec![false; cores],
            foreign,
            pending: Vec::new(),
            active: Vec::new(),
            history,
            grants: 0,
            last_fair: 0,
            sequence: 0,
            interactive: 0,
            capacity,
        }
    }

    /// Adds one new request of a root of the enforced limit `limit`. Its action capacity is that of the smaller of the
    /// host ceiling and that limit. A duplicate ID on one connection is a protocol error.
    pub(super) fn ask(&mut self, key: Key, demand: Demand, limits: Vec<Limit>) -> Result<(), &'static str> {
        if self.pending.iter().any(|queued| queued.key == key) || self.active.iter().any(|active| active.key == key) {
            return Err("the machine request ID is already in use");
        }
        if usize::from(demand.cores) > self.used.len() {
            return Err("the CPU demand exceeds the complete machine capacity");
        }
        let queued = Queued {
            key,
            estimate: self.estimate(&demand),
            demand,
            capacity: limits.iter().fold(self.capacity, |capacity, limit| {
                capacity.min(limit.bytes.saturating_sub(super::reserve(limit.bytes)))
            }),
            limits,
            before: self.grants,
            sequence: self.sequence,
        };
        if queued.memory() > queued.capacity {
            return Err("the memory estimate exceeds the complete action capacity");
        }
        self.pending.push(queued);
        self.sequence = self.sequence.saturating_add(1);
        Ok(())
    }

    /// Selects eligible work. A request that waits withholds no capacity. Each request that fits can start beside an
    /// older request that does not fit, such as an exclusive one. So a holder that waits for another command, which
    /// needs a grant, cannot stop the machine.
    pub(super) fn next(&self, room: &Room, pressure: bool) -> Option<Grant> {
        if pressure || self.active.iter().any(|active| active.exclusive) {
            return None;
        }
        let slots: Vec<u16> = (self.used.iter().zip(&self.foreign).enumerate())
            .filter_map(|(slot, (&used, &foreign))| (!used && !foreign).then(|| u16::try_from(slot).ok()).flatten())
            .collect();
        let idle = slots.len() == self.used.len();
        let fits = |queued: &&Queued| {
            let count = match queued.demand.class {
                Class::Exclusive => self.used.len(),
                _ => usize::from(queued.demand.cores),
            };
            // Free memory excludes the byte credits of each live runtime, also those of the client that asks. So a
            // request at the capacity never fits beside them. It runs once no other grant runs, with at most the free
            // bytes, so it never waits for those credits and leaves the runtime reserve to them. An explicit demand
            // below the capacity keeps its bytes, and fits only when they are free.
            let free = room.free(&queued.limits);
            count <= slots.len() && (idle || !queued.alone()) && queued.needed(idle) <= free
        };
        // After eight other grants, the oldest waiter that fits wins one grant. Then the oldest waiter that fits and
        // needs the whole machine wins, as it fits only while the machine is free.
        let whole = || {
            (self.pending.iter().filter(fits))
                .filter(|queued| queued.demand.class == Class::Exclusive || queued.alone())
                .min_by_key(|queued| queued.sequence)
        };
        let fair = self
            .pending
            .iter()
            .filter(|queued| {
                self.grants.saturating_sub(queued.before) >= 8 && self.grants.saturating_sub(self.last_fair) >= 8
            })
            .filter(fits)
            .min_by_key(|queued| queued.sequence);
        let picked = fair.or_else(whole).or_else(|| {
            let ordinary = self
                .pending
                .iter()
                .filter(fits)
                .any(|queued| queued.demand.class != Class::Interactive);
            self.pending.iter().filter(fits).max_by_key(|queued| {
                let preferred = match ordinary && self.interactive >= 4 {
                    true => queued.demand.class != Class::Interactive,
                    false => queued.demand.class == Class::Interactive,
                };
                (preferred, queued.demand.priority, std::cmp::Reverse(queued.sequence))
            })
        })?;
        let count = match picked.demand.class {
            Class::Exclusive => self.used.len(),
            _ => usize::from(picked.demand.cores),
        };
        Some(Grant {
            fair: fair.is_some(),
            key: picked.key,
            slots: slots.into_iter().take(count).collect(),
            memory: match picked.alone() {
                true => picked.capacity.min(room.free(&picked.limits)),
                false => picked.memory(),
            },
            limits: picked.limits.clone(),
        })
    }

    /// Commits the selected request after the driver reserves its memory.
    pub(super) fn start(&mut self, grant: &Grant) {
        let index = self
            .pending
            .iter()
            .position(|queued| queued.key == grant.key)
            .expect("a selected request is queued");
        let queued = self.pending.remove(index);
        self.interactive = match queued.demand.class {
            Class::Interactive => self.interactive.saturating_add(1),
            _ => 0,
        };
        self.grants = self.grants.saturating_add(1);
        if grant.fair {
            self.last_fair = self.grants;
        }
        for &slot in &grant.slots {
            self.used[usize::from(slot)] = true;
        }
        self.active.push(Active {
            key: grant.key,
            slots: grant.slots.clone(),
            exclusive: queued.demand.class == Class::Exclusive,
        });
    }

    /// Removes a cancelled wait or a returned grant. The driver checks native locks before it reuses released slots.
    pub(super) fn release(&mut self, key: Key) -> Vec<u16> {
        self.pending.retain(|queued| queued.key != key);
        let Some(index) = self.active.iter().position(|active| active.key == key) else {
            return Vec::new();
        };
        let active = self.active.swap_remove(index);
        for &slot in &active.slots {
            self.used[usize::from(slot)] = false;
        }
        active.slots
    }

    /// Each request of an ended connection, including its active grants.
    pub(super) fn keys(&self, client: usize) -> Vec<Key> {
        self.pending
            .iter()
            .map(|queued| queued.key)
            .chain(self.active.iter().map(|active| active.key))
            .filter(|key| key.client == client)
            .collect()
    }

    pub(super) fn foreign(&mut self, slot: u16, held: bool) {
        self.foreign[usize::from(slot)] = held;
    }

    /// The current wait reason of each queued request.
    pub(super) fn waits(&self, room: &Room, pressure: bool) -> impl Iterator<Item = (Key, Decision)> {
        let exclusive = self.active.iter().any(|active| active.exclusive);
        let idle = self.active.is_empty() && !self.foreign.contains(&true);
        self.pending.iter().map(move |queued| {
            let requested = queued.needed(idle);
            let available = room.free(&queued.limits);
            let reason = if exclusive || !idle && queued.demand.class == Class::Exclusive {
                Wait::Exclusive
            } else if pressure {
                Wait::Pressure
            } else if requested > available {
                Wait::Memory
            } else if !idle && queued.alone() {
                Wait::Exclusive
            } else {
                Wait::Cpu
            };
            (
                queued.key,
                Decision {
                    reason,
                    requested,
                    available,
                },
            )
        })
    }

    /// Keeps the peak of a unit of work that ended: the newest sample of each unit. A full history drops its lightest
    /// sample, the oldest of them first: the default of [`Policy::estimate`] covers a light unit, and the sample of a
    /// heavy unit keeps two of them from one start.
    pub(super) fn observe(&mut self, sample: Sample) {
        if !valid(&sample) {
            return;
        }
        self.history.retain(|known| known.unit != sample.unit);
        self.history.push(sample);
        if self.history.len() > HISTORY {
            let lightest = (0..self.history.len())
                .min_by_key(|&index| self.history[index].peak)
                .expect("a full history has samples");
            self.history.remove(lightest);
        }
    }

    pub(super) fn history(&self) -> &[Sample] {
        &self.history
    }

    /// The bytes that a request reserves at its grant: the last peak of its unit of work, or [`UNSEEN`] above its
    /// demand for a unit with no sample, and a quarter more. It is at least the demand. The estimate of one unit says
    /// nothing of another: of 689 processes of a cold build of Bevy, 24 had a peak above 512 MiB, and the heaviest had
    /// 5 GiB. So an unseen unit takes no sample of another unit. The ledger follows the footprint of each run instead
    /// (`Credits::observe`): a unit that grows past its estimate keeps later work out while it runs.
    ///
    /// A sample of the footprint holds no clean file page of an input. A link with a sample adds no input bytes to
    /// it: each link that reads a library shares its pages, and the host drops them first. A link of Bevy with a
    /// footprint of 1.1 GiB and 2.1 GiB of inputs had 2.1 GiB resident.
    fn estimate(&self, demand: &Demand) -> u64 {
        let Some(unit) = demand.unit else { return demand.memory };
        let known = self.history.iter().rev().find(|sample| sample.unit == unit);
        let peak = known.map_or_else(|| demand.memory.saturating_add(UNSEEN), |sample| sample.peak);
        let estimate = peak.saturating_add(peak / 4).max(demand.memory);
        estimate.div_ceil(QUANTUM).saturating_mul(QUANTUM)
    }
}

/// The bytes of a unit of work with no sample, above its demand.
const UNSEEN: u64 = 512 * 1024 * 1024;

/// Whether a sample can supply an estimate. A zero or unknown peak never replaces a positive sample.
fn valid(sample: &Sample) -> bool {
    sample.peak > 0 && sample.measure != Measure::Unknown
}

#[cfg(test)]
mod tests;
