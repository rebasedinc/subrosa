//! Resource accounting for one timed set of clients. The caller and its probes stay outside the workload.

use super::{Memory, ProcessResult, ProcessSpec, start_for};
use crate::sys::rt::{Runtime, all};
use std::{
    cell::Cell,
    io,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use super::linux as native;
#[cfg(target_os = "macos")]
use super::macos as native;
#[cfg(unix)]
use std::{cell::RefCell, collections::BTreeMap};

/// One trial, from the first launch to the last observed client exit.
#[derive(Debug)]
pub struct Measurement {
    /// Elapsed time, including client startup.
    pub wall: Duration,
    /// Total user and system CPU. A failed counter has no value.
    pub cpu: Option<Duration>,
    /// The native source of the CPU time.
    pub cpu_counter: &'static str,
    /// The kernel peak or the highest simultaneous footprint sample.
    pub memory: Memory,
    /// Command outcomes and captured output, in launch order.
    pub results: Vec<ProcessResult>,
}

/// Run all clients concurrently. With `collect` off, keep elapsed time and passive CPU accounting for the observer control.
/// Client limits, cache state, and product instrumentation come from the same commands in both modes.
///
/// # Errors
///
/// A workload requires 1 to 4096 clients with deadlines. A failure to launch, supervise, or clean up returns an error.
pub fn measure(specs: &[ProcessSpec], collect: bool) -> io::Result<Measurement> {
    if !(1..=4096).contains(&specs.len()) || specs.iter().any(|spec| spec.deadline.is_none()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a workload requires 1 to 4096 clients with deadlines",
        ));
    }
    Runtime::new()?.run(async |context| {
        // This private runtime has no machine account. Its local token lets all clients start on the same turn.
        let token = context.tokens().acquire().await?;
        let workload = Workload::new(collect, specs.len())?;
        let clients = specs
            .iter()
            .map(|spec| async {
                start_for(
                    context,
                    spec,
                    &token,
                    std::future::pending(),
                    |_| {},
                    (false, None, Some(&workload)),
                    #[cfg(windows)]
                    None,
                )
                .await?
                .end()
                .await
            })
            .collect();
        let started = Instant::now();
        let results = all(clients).await.into_iter().collect::<io::Result<Vec<_>>>()?;
        let ended = workload
            .ended
            .get()
            .ok_or_else(|| io::Error::other("no client exit in the timed workload"))?;
        let (cpu, cpu_counter, memory) = workload.finish(started, specs)?;
        Ok(Measurement {
            wall: ended.duration_since(started),
            cpu,
            cpu_counter,
            memory,
            results,
        })
    })
}

pub(super) struct Workload {
    ended: Cell<Option<Instant>>,
    #[cfg(unix)]
    collect: bool,
    remaining: Cell<usize>,
    #[cfg(any(target_os = "linux", windows))]
    counters: Cell<Option<(Option<Duration>, Memory)>>,
    client_cpu: Cell<Option<Duration>>,
    #[cfg(unix)]
    family: RefCell<Family>,
    #[cfg(target_os = "linux")]
    pub(super) group: Option<native::TrialGroup>,
    #[cfg(windows)]
    pub(super) job: Option<std::os::windows::io::OwnedHandle>,
}

impl Workload {
    fn new(collect: bool, clients: usize) -> io::Result<Self> {
        // Start the process guardian or parent job before the first timed launch.
        super::completion_info()?;
        Ok(Self {
            ended: Cell::default(),
            #[cfg(unix)]
            collect,
            remaining: Cell::new(clients),
            #[cfg(any(target_os = "linux", windows))]
            counters: Cell::default(),
            client_cpu: Cell::new(Some(Duration::ZERO)),
            #[cfg(unix)]
            family: RefCell::default(),
            #[cfg(target_os = "linux")]
            group: if collect { native::TrialGroup::new()? } else { None },
            #[cfg(windows)]
            job: collect.then(|| super::windows::job(0)).transpose()?,
        })
    }

    pub(super) fn samples(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.collect
        }
        #[cfg(target_os = "linux")]
        {
            self.collect && self.group.is_none()
        }
        #[cfg(windows)]
        {
            false
        }
    }

    #[cfg(unix)]
    pub(super) fn started(&self, pid: u32) {
        if self.samples() {
            self.family.borrow_mut().started(pid);
        }
    }

    pub(super) fn exited(&self, _id: Option<u32>, tree: &super::Tree) {
        self.remaining.set(self.remaining.get() - 1);
        let last = self.remaining.get() == 0;
        if last {
            self.ended.set(Some(Instant::now()));
        }
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group {
            if last {
                self.counters.set(Some(group.read()));
            }
            return;
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            if last {
                self.counters.set(Some((
                    super::windows::job_cpu(job),
                    super::windows::job_memory(job, super::Status::Exited(0)),
                )));
            }
            return;
        }
        self.client_cpu
            .set(self.client_cpu.get().and_then(|cpu| cpu.checked_add(tree.cpu()?)));
        #[cfg(unix)]
        if let Some(pid) = _id {
            self.family.borrow_mut().known.remove(&pid);
        }
    }

    pub(super) fn sample(&self) {
        #[cfg(unix)]
        self.family.borrow_mut().sample();
    }

    fn finish(self, _started: Instant, _specs: &[ProcessSpec]) -> io::Result<(Option<Duration>, &'static str, Memory)> {
        #[cfg(target_os = "linux")]
        if let Some(group) = self.group {
            let limit = _specs
                .iter()
                .filter_map(|spec| spec.deadline)
                .max()
                .expect("each measured client has a deadline");
            group.finish(_started, limit)?;
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some((cpu, memory)) = self.counters.get() {
            return Ok((
                cpu,
                if cfg!(windows) {
                    "job-accounting"
                } else {
                    "cgroup-cpu-stat"
                },
                memory,
            ));
        }
        #[cfg(unix)]
        let memory = {
            let family = self.family.into_inner();
            if family.incomplete {
                Memory::default()
            } else {
                Memory::sampled(family.peak, false)
            }
        };
        #[cfg(windows)]
        let memory = Memory::default();
        Ok((
            self.client_cpu.get(),
            if cfg!(windows) {
                "client-jobs"
            } else {
                "waited-children"
            },
            memory,
        ))
    }
}

/// PID and birth time keep a sampled descendant in the family after reparenting.
#[cfg(unix)]
#[derive(Default)]
pub(super) struct Family {
    known: BTreeMap<u32, u64>,
    last: Option<Instant>,
    peak: u64,
    incomplete: bool,
}

#[cfg(unix)]
impl Family {
    /// The largest simultaneous sum that a completed scan observed.
    pub(super) fn peak(&self) -> u64 {
        self.peak
    }

    pub(super) fn started(&mut self, pid: u32) {
        if let Some((_, birth)) = native::parentage(pid) {
            self.known.insert(pid, birth);
        } else {
            self.incomplete = true;
        }
    }

    pub(super) fn sample(&mut self) {
        if self.incomplete || self.last.is_some_and(|last| last.elapsed() < super::SAMPLING) {
            return;
        }
        self.last = Some(Instant::now());
        // One bounded walk serves all clients. Recheck the identity and parent before accepting a discovered child.
        const LIMIT: usize = 32768;
        let mut pending: Vec<_> = self
            .known
            .iter()
            .map(|(&pid, &birth)| (pid, Some(birth), None))
            .collect();
        let mut seen = BTreeMap::new();
        let mut total = 0u64;
        #[cfg(target_os = "linux")]
        let mut lists = None;
        #[cfg(target_os = "macos")]
        let mut children = Vec::new();
        let mut visits = 0;
        while let Some((pid, birth, parent)) = pending.pop() {
            visits += 1;
            if visits > LIMIT {
                self.incomplete = true;
                return;
            }
            let std::collections::btree_map::Entry::Vacant(unseen) = seen.entry(pid) else {
                continue;
            };
            let Some((now_parent, now_birth)) = native::parentage(pid) else {
                continue;
            };
            if birth.is_some_and(|old| old != now_birth) || parent.is_some_and(|old| old != now_parent) {
                continue;
            }
            unseen.insert(now_birth);
            let bytes = native::physical_bytes(pid);
            #[cfg(target_os = "linux")]
            let children = {
                if lists.is_none() && !native::childless(pid) {
                    let Some(snapshot) = native::child_lists() else {
                        self.incomplete = true;
                        return;
                    };
                    lists = Some(snapshot);
                }
                lists
                    .as_ref()
                    .and_then(|lists| lists.get(&pid))
                    .map_or(&[][..], Vec::as_slice)
            };
            #[cfg(target_os = "macos")]
            let listed = native::children(pid, &mut children);
            if native::parentage(pid).is_some_and(|(_, again)| again == now_birth) {
                #[cfg(target_os = "macos")]
                if !listed {
                    self.incomplete = true;
                    return;
                }
                let Some(bytes) = bytes else {
                    self.incomplete = true;
                    return;
                };
                total = total.saturating_add(bytes);
                if pending.len() + children.len() > LIMIT {
                    self.incomplete = true;
                    return;
                }
                pending.extend(children.iter().map(|&child| (child, None, Some(pid))));
            }
        }
        self.known = seen;
        self.peak = self.peak.max(total);
    }
}
