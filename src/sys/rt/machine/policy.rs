//! The machine queue. The driver supplies memory availability and native slot ownership.

use crate::digest::B3;
use crate::format::admission::{Class, Decision, Demand, HISTORY, Limit, Measure, Sample, Unit, Wait, Work};

use super::{QUANTUM, Resource};
use crate::sys::rt::MOST_TOKENS;
use std::collections::BTreeMap;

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
    /// Each later case needs fewer bytes than every earlier choice for this place.
    alternatives: Vec<(B3, u64)>,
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

    /// The first case that fits. Every choice has the same root, CPU demand and queue position.
    fn choice(&self, free: u64, idle: bool) -> Option<(Option<B3>, u64)> {
        if (idle || !self.alone()) && self.needed(idle) <= free {
            return Some((None, self.memory().min(free)));
        }
        self.alternatives
            .iter()
            .find_map(|&(key, bytes)| (bytes < self.capacity && bytes <= free).then_some((Some(key), bytes)))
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
#[derive(Clone, Debug, Default)]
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
        self.change(limits, |free| free.saturating_sub(bytes));
    }

    /// Changes the free bytes of each controller that accounts for the grants of a root with `limits`.
    fn change(&mut self, limits: &[Limit], change: impl Fn(u64) -> u64) {
        self.host = change(self.host);
        for (scope, under) in &mut self.limits {
            if limits.iter().any(|&limit| scope.covers(limit)) {
                *under = change(*under);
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
    pub(super) resource: Resource,
    pub(super) case: Option<B3>,
    fair: bool,
}

#[derive(Debug)]
struct Active {
    key: Key,
    slots: Vec<u16>,
    /// The memory of the grant of a test process, which holds no CPU slot.
    test: Option<u64>,
}

/// One owner of admission order and slot assignment. A grant holds its slots until release.
#[derive(Debug)]
pub(super) struct Policy {
    cores: usize,
    /// Native lease rows in use, including rows in custody after their client disconnects.
    held: BTreeMap<u16, Resource>,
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
        if self.contended(room) || self.exclusive() {
            return 0;
        }
        self.free_cpu().min(self.free_rows())
    }

    fn exclusive(&self) -> bool {
        self.held.values().any(|&resource| resource == Resource::Exclusive)
    }

    fn free_cpu(&self) -> usize {
        self.cores.saturating_sub(
            self.held
                .values()
                .filter(|&&resource| resource != Resource::TestMemory)
                .count(),
        )
    }

    fn free_rows(&self) -> usize {
        MOST_TOKENS - self.held.len()
    }

    fn idle(&self) -> bool {
        self.held.is_empty()
    }

    pub(super) fn waiting(&self, key: Key) -> bool {
        self.pending.iter().any(|queued| queued.key == key)
    }
    pub(super) fn new(cores: usize, history: Vec<Sample>, capacity: u64) -> Self {
        Self {
            cores,
            held: BTreeMap::new(),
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
        if usize::from(demand.cores) > self.cores {
            return Err("the CPU demand exceeds the complete machine capacity");
        }
        let queued = Queued {
            key,
            estimate: self.estimate(&demand),
            alternatives: Vec::new(),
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

    /// Adds alternatives to the same request. A grant racing the offer has already selected its case.
    pub(super) fn offer(&mut self, key: Key, cases: &[B3]) -> Option<Vec<B3>> {
        let index = self.pending.iter().position(|q| q.key == key && q.demand.cores == 0)?;
        let mut demand = self.pending[index].demand.clone();
        for &case in cases {
            demand.unit = Some(Unit {
                key: case,
                work: Work::Test,
            });
            let estimate = self.estimate(&demand);
            let queued = &mut self.pending[index];
            if estimate < queued.alternatives.last().map_or(queued.estimate, |&(_, bytes)| bytes) {
                // The history has at most HISTORY distinct peaks, plus the default. Keep the lightest
                // offer even when a concurrent history change introduces an additional estimate.
                if queued.alternatives.len() == HISTORY + 1 {
                    queued.alternatives.pop();
                }
                queued.alternatives.push((case, estimate));
            }
        }
        Some(self.pending[index].alternatives.iter().map(|&(case, _)| case).collect())
    }

    /// Whether the command of the connection `client` holds a grant.
    fn holds(&self, client: usize) -> bool {
        self.active.iter().any(|grant| grant.key.client == client)
    }

    /// The bytes that `queued` can take now. A test gets none while only tests of its command keep other work from its
    /// memory: an action of the command, or the request of a command that holds no grant. So that work waits at most for
    /// the tests that run now. While other grants hold that memory, it waits in each case, and tests start. A command
    /// that runs no test starts its next one in each case, so a test that waits for another command ends.
    fn free(&self, queued: &Queued, room: &Room) -> u64 {
        let free = room.free(&queued.limits);
        if queued.demand.cores > 0 {
            return free;
        }
        let client = queued.key.client;
        let (mut tests, mut bytes) = (0, 0_u64);
        for memory in (self.active.iter().filter(|grant| grant.key.client == client)).filter_map(|grant| grant.test) {
            (tests, bytes) = (tests + 1, bytes.saturating_add(memory));
        }
        if tests == 0 {
            return free;
        }
        let mut after = room.clone();
        after.change(&queued.limits, |free| free.saturating_add(bytes));
        let mut waiting = self.pending.iter().filter(|other| match other.key.client == client {
            true => other.demand.cores > 0,
            false => !self.holds(other.key.client),
        });
        let kept = waiting.any(|other| match other.alone() {
            true => tests == self.held.len(),
            false => other.memory() > room.free(&other.limits) && other.memory() <= after.free(&other.limits),
        });
        if kept { 0 } else { free }
    }

    /// Selects eligible work. A request that waits withholds no capacity, except from tests ([`Policy::free`]). Each
    /// request that fits can start beside an older request that does not fit, such as an exclusive one. So a holder that
    /// waits for another command, which needs a grant, cannot stop the machine.
    pub(super) fn next(&self, room: &Room, pressure: bool) -> Option<Grant> {
        if pressure || self.exclusive() {
            return None;
        }
        let idle = self.idle();
        let free_cpu = self.free_cpu();
        let free_rows = self.free_rows();
        let fits = |queued: &&Queued| {
            let count = match queued.demand.class {
                Class::Exclusive => self.cores,
                _ => usize::from(queued.demand.cores),
            };
            // Free memory excludes the byte credits of each live runtime, also those of the client that asks. So a
            // request at the capacity never fits beside them. It runs once no other grant runs, with at most the free
            // bytes, so it never waits for those credits and leaves the runtime reserve to them. An explicit demand
            // below the capacity keeps its bytes, and fits only when they are free.
            let free = self.free(queued, room);
            count.max(1) <= free_rows
                && count <= free_cpu
                && (idle || queued.demand.class != Class::Exclusive)
                && queued.choice(free, idle).is_some()
        };
        // After eight other grants, the oldest waiter that fits wins one grant. Then the oldest waiter that fits and
        // needs the whole machine wins, as it fits only while the machine is free.
        let whole = || {
            (self.pending.iter().filter(fits))
                .filter(|queued| queued.demand.class == Class::Exclusive || idle && queued.alone())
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
                // The critical path of a small command is always the shorter one. So a command that holds no grant goes
                // before each command that holds one, and only then does the longest path win.
                let first = !self.holds(queued.key.client);
                (
                    preferred,
                    first,
                    queued.demand.priority,
                    std::cmp::Reverse(queued.sequence),
                )
            })
        })?;
        let count = match picked.demand.class {
            Class::Exclusive => self.cores,
            _ => usize::from(picked.demand.cores),
        };
        let resource = Resource::of(&picked.demand);
        let slots = (0..u16::try_from(MOST_TOKENS).expect("each native row fits u16"))
            .filter(|slot| !self.held.contains_key(slot))
            .take(count.max(1))
            .collect();
        let (case, memory) = picked.choice(self.free(picked, room), idle)?;
        Some(Grant {
            resource,
            case,
            fair: fair.is_some(),
            key: picked.key,
            slots,
            memory,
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
            self.hold(slot, grant.resource);
        }
        self.active.push(Active {
            key: grant.key,
            slots: grant.slots.clone(),
            test: (grant.resource == Resource::TestMemory).then_some(grant.memory),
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
            self.freed(slot);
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

    /// Counts the resource of a new grant or a native lock recovered after service takeover.
    pub(super) fn hold(&mut self, slot: u16, resource: Resource) {
        self.held.insert(slot, resource);
    }

    pub(super) fn freed(&mut self, slot: u16) {
        self.held.remove(&slot);
    }

    /// The current wait reason of each queued request.
    pub(super) fn waits(&self, room: &Room, pressure: bool) -> impl Iterator<Item = (Key, Decision)> {
        let exclusive = self.exclusive();
        let idle = self.idle();
        self.pending.iter().map(move |queued| {
            let first = queued.needed(idle);
            let requested = queued.alternatives.last().map_or(first, |&(_, bytes)| bytes.min(first));
            let available = self.free(queued, room);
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

    /// Keeps the peak of a unit of work that ended: the newest sample of each unit. A full history drops its oldest
    /// sample of at most [`UNSEEN`], which the default of [`Policy::estimate`] covers. So the light units that ran
    /// last keep their samples, and the sample of a heavy unit keeps two of them from one start. A history of heavy
    /// units only drops its lightest sample, the oldest of them first.
    pub(super) fn observe(&mut self, sample: Sample) {
        if !valid(&sample) {
            return;
        }
        self.history.retain(|known| known.unit != sample.unit);
        self.history.push(sample);
        if self.history.len() > HISTORY {
            let dropped = (0..self.history.len())
                .min_by_key(|&index| self.history[index].peak.max(UNSEEN))
                .expect("a full history has samples");
            self.history.remove(dropped);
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
