//! The probe versions that each requirement is matched against, and the
//! checksum of which ones it matches. The oracle and `tests/semver_fixtures.rs`
//! (through `#[path]`) share this file without change, so both list the same
//! probes. Expected answers still come only from the `semver` crate.

use std::collections::BTreeSet;

/// Versions probed for every requirement, whatever its comparators say.
const FIXED_PROBES: &[(u64, u64, u64, &str)] = &[
    (0, 0, 0, ""),
    (0, 0, 1, ""),
    (0, 1, 0, ""),
    (1, 0, 0, ""),
    (1, 0, 0, "alpha"),
    (u64::MAX, u64::MAX, u64::MAX, ""),
];

/// Probe versions for a requirement. Each comparator gives each of its parts
/// and their neighbours (0, 1, 5 when omitted). These cross with the
/// prereleases none, `0`, `alpha`, and the own prerelease of the comparator.
/// Sorted by (numbers, prerelease text), so both sides list them in the same
/// order.
pub(crate) fn probes<'a>(
    comparators: impl IntoIterator<Item = (u64, Option<u64>, Option<u64>, &'a str)>,
) -> BTreeSet<(u64, u64, u64, &'a str)> {
    let around = |n: Option<u64>| match n {
        Some(n) => [Some(0), n.checked_sub(1), Some(n), n.checked_add(1)],
        None => [Some(0), Some(1), Some(5), None],
    };
    let mut set: BTreeSet<_> = FIXED_PROBES.iter().copied().collect();
    for (major, minor, patch, pre) in comparators {
        let minors = around(minor);
        let patches = around(patch);
        for a in around(Some(major)).into_iter().flatten() {
            for b in minors.into_iter().flatten() {
                for c in patches.into_iter().flatten() {
                    for p in ["", "0", "alpha", pre] {
                        set.insert((a, b, c, p));
                    }
                }
            }
        }
    }
    set
}

/// FNV-1a over one byte per probe: 1 if it matches, 0 if not.
pub(crate) fn checksum(matches: impl Iterator<Item = bool>) -> u64 {
    matches.fold(0xcbf2_9ce4_8422_2325, |hash, matched| {
        (hash ^ u64::from(matched)).wrapping_mul(0x0100_0000_01b3)
    })
}
