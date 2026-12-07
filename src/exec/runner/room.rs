//! The room of a run: the places of each group of the root `[test]`, and the room of the store below its floor.

use super::Class;
use crate::{
    engine::Cx,
    sys::rt::{self, Mutex},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// The places of each group of the root `[test]`, by its index: a semaphore of its `threads`, for a group that sets
/// them. The places of a group count the cases of one run.
pub(in crate::exec) type Places = Vec<Option<Arc<tokio::sync::Semaphore>>>;

/// The bytes of the starts of the test runs of one command: one FIFO semaphore of 8 MiB units,
/// sized to the action capacity of the host, and the last sample of host pressure. A start takes its units after its
/// token, and gives them back when its process tree ends. Each holder of units runs a process that ends, so each wait
/// for units ends.
#[derive(Debug)]
pub(in crate::exec) struct Room {
    /// The units that no start holds.
    units: Arc<tokio::sync::Semaphore>,
    /// The units of the action capacity, at least one.
    all: u32,
    /// The last sample of host pressure, and when it was taken.
    pressure: Mutex<Option<(Instant, bool)>>,
}

/// The bytes of one unit of a [`Room`].
const UNIT: u64 = 8 * 1024 * 1024;

/// The most age of a sample of host pressure that a start of a [`Room`] takes.
const PRESSURE: Duration = Duration::from_millis(10);

/// The room of the command of `cx`: of the action capacity of the host for the shared runs of `sr test`, else of no
/// bound, which reads no memory of the host. A host that gives no memory facts gives no bound.
pub(in crate::exec) fn room(cx: &mut Cx<'_>) -> Room {
    let shared = cx
        .lent::<crate::exec::Report>()
        .and_then(|report| report.tests.as_ref())
        .is_some_and(|tests| tests.class == Class::Shared);
    let capacity = shared
        .then(rt::memory)
        .and_then(Result::ok)
        .map(|(capacity, _)| capacity);
    Room::new(capacity.unwrap_or(u64::MAX))
}

impl Room {
    pub(in crate::exec) fn new(capacity: u64) -> Self {
        let all = u32::try_from(capacity / UNIT)
            .unwrap_or(u32::MAX)
            .clamp(1, u32::MAX >> 4);
        Self {
            units: Arc::new(tokio::sync::Semaphore::new(usize::try_from(all).unwrap_or(usize::MAX))),
            all,
            pressure: Mutex::new(None),
        }
    }

    /// Takes the units of a start on `tokens` of the `jobs` tokens of the command, whose recorded peak is `peak` bytes,
    /// in the order of the requests: the peak rounded up to 8 MiB, plus 25 percent, or with no record the share of a
    /// token, the capacity over `jobs`, for each token. A start takes at most each unit, so it always starts when no
    /// other start holds units. With `alone`, and under host pressure while another start holds units, it takes each
    /// unit, so it runs alone. `None` when the room closed.
    pub(in crate::exec) async fn take(
        &self,
        runtime: &rt::Context,
        (peak, alone): (Option<u64>, bool),
        (tokens, jobs): (usize, usize),
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let wide = |count: usize| u64::try_from(count).unwrap_or(u64::MAX);
        let units = match peak {
            Some(peak) => peak.div_ceil(UNIT).saturating_mul(5).div_ceil(4),
            None => (u64::from(self.all) / wide(jobs.max(1)))
                .max(1)
                .saturating_mul(wide(tokens)),
        };
        let held = self.units.available_permits() < usize::try_from(self.all).unwrap_or(usize::MAX);
        let units = match alone || (held && self.pressed(runtime).await) {
            true => self.all,
            false => u32::try_from(units).unwrap_or(u32::MAX).clamp(1, self.all),
        };
        Arc::clone(&self.units).acquire_many_owned(units).await.ok()
    }

    /// Whether the host reports memory pressure, from a sample of at most [`PRESSURE`]. A host that gives no memory
    /// facts reports none: the units still bound the starts.
    async fn pressed(&self, runtime: &rt::Context) -> bool {
        let sample = *self.pressure.lock();
        if let Some((_, pressure)) = sample.filter(|(taken, _)| taken.elapsed() < PRESSURE) {
            return pressure;
        }
        let pressure = runtime
            .blocking(0, || rt::memory().is_ok_and(|(_, pressure)| pressure))
            .await;
        *self.pressure.lock() = Some((Instant::now(), pressure));
        pressure
    }
}

/// The places of the groups of the root `[test]` of the run of `cx`.
pub(in crate::exec) fn places(cx: &mut Cx<'_>) -> Places {
    let tests = cx
        .lent::<crate::exec::Report>()
        .and_then(|report| report.tests.as_ref());
    let groups = tests.iter().flat_map(|tests| &tests.settings.groups);
    let places = |threads: u32| {
        Arc::new(tokio::sync::Semaphore::new(
            usize::try_from(threads).unwrap_or(usize::MAX),
        ))
    };
    groups.map(|group| group.threads.map(places)).collect()
}
