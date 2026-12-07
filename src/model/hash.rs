//! The hasher for in-memory maps and sets, and the checksum of a state file.
//!
//! Each in-memory hash table uses [`FastState`]: the rapidhash of rscrypto,
//! with a seed taken once in each process. Thus maps keyed by untrusted names
//! (registry packages, manifest keys) resist hash flooding. Nothing may depend
//! on the iteration order.

use std::hash::BuildHasher;

use rscrypto::{RapidHash64, RapidHasher, RapidSeededState};

/// The build hasher for every in-memory table.
#[derive(Clone, Copy, Debug)]
pub struct FastState(RapidSeededState);

impl Default for FastState {
    #[inline]
    fn default() -> Self {
        Self(process_state())
    }
}

impl BuildHasher for FastState {
    type Hasher = RapidHasher;

    #[inline]
    fn build_hasher(&self) -> RapidHasher {
        self.0.build_hasher()
    }
}

/// One seed per process, from std's randomly keyed `RandomState`.
#[cfg(not(fuzzing))]
fn process_state() -> RapidSeededState {
    static STATE: std::sync::OnceLock<RapidSeededState> = std::sync::OnceLock::new();
    *STATE.get_or_init(|| RapidSeededState::new(std::hash::RandomState::new().hash_one(0_u8)))
}

/// Fuzz builds hash with a fixed seed, so a seeded fuzz run reaches the same coverage each time.
#[cfg(fuzzing)]
fn process_state() -> RapidSeededState {
    RapidSeededState::new(0)
}

/// A `HashMap` using [`FastState`].
#[expect(
    clippy::disallowed_types,
    reason = "the one table type, with the hasher of this module"
)]
pub type FastMap<K, V> = std::collections::HashMap<K, V, FastState>;

/// A `HashSet` using [`FastState`].
#[expect(
    clippy::disallowed_types,
    reason = "the one table type, with the hasher of this module"
)]
pub type FastSet<K> = std::collections::HashSet<K, FastState>;

/// The checksum of `bytes`: the rapidhash of rscrypto with its fixed seed. It finds damage, not attacks. It holds only
/// within one build of `sr`.
#[must_use]
pub fn checksum(bytes: &[u8]) -> u64 {
    RapidHash64::hash(bytes)
}
