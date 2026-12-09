//! Requirement matching, by the rules of Cargo (the `semver` crate).

use std::cmp::Ordering;

use super::{Comparator, Op, Version, VersionReq};

pub(super) fn req(req: &VersionReq, version: &Version) -> bool {
    if !req
        .comparators
        .iter()
        .all(|comparator| comparator_matches(comparator, version))
    {
        return false;
    }
    // A prerelease needs explicit consent: some comparator must name its exact
    // `major.minor.patch` with a prerelease of its own.
    version.pre.is_empty()
        || req
            .comparators
            .iter()
            .any(|comparator| names_prerelease_of(comparator, version))
}

pub(super) fn comparator_matches(comparator: &Comparator, version: &Version) -> bool {
    match comparator.op() {
        Op::Exact | Op::Wildcard => exact(comparator, version),
        Op::Greater => compare(comparator, version) == Some(Ordering::Greater),
        Op::GreaterEq => exact(comparator, version) || compare(comparator, version) == Some(Ordering::Greater),
        Op::Less => compare(comparator, version) == Some(Ordering::Less),
        Op::LessEq => exact(comparator, version) || compare(comparator, version) == Some(Ordering::Less),
        Op::Tilde => tilde(comparator, version),
        Op::Caret => caret(comparator, version),
    }
}

/// Every given part equals the version's, and so does the prerelease.
fn exact(comparator: &Comparator, version: &Version) -> bool {
    version.major == comparator.major()
        && comparator.minor().is_none_or(|minor| version.minor == minor)
        && comparator.patch().is_none_or(|patch| version.patch == patch)
        && version.pre == *comparator.pre()
}

/// How `version` compares to the comparator, deciding at the first differing
/// part. `None` when the version agrees on every part the comparator gives
/// but the comparator omits the next one: then it is neither above nor below.
fn compare(comparator: &Comparator, version: &Version) -> Option<Ordering> {
    if version.major != comparator.major() {
        return Some(version.major.cmp(&comparator.major()));
    }
    let minor = comparator.minor()?;
    if version.minor != minor {
        return Some(version.minor.cmp(&minor));
    }
    let patch = comparator.patch()?;
    if version.patch != patch {
        return Some(version.patch.cmp(&patch));
    }
    Some(version.pre.cmp(comparator.pre()))
}

/// `~M.m.p` is `>=M.m.p, <M.(m+1).0`. `~M.m` is `M.m.*`. `~M` is `M.*`.
fn tilde(comparator: &Comparator, version: &Version) -> bool {
    if version.major != comparator.major() || comparator.minor().is_some_and(|minor| version.minor != minor) {
        return false;
    }
    match comparator.patch() {
        Some(patch) if version.patch != patch => version.patch > patch,
        _ => version.pre >= *comparator.pre(),
    }
}

/// `^M.m.p` keeps the leftmost nonzero part fixed: `^1.2.3` is `>=1.2.3, <2`,
/// `^0.2.3` is `>=0.2.3, <0.3`, `^0.0.3` is `=0.0.3`. Partial forms widen:
/// `^1.2` is `>=1.2, <2`, `^0.2` is `0.2.*`, `^1` and `^0` are `M.*`.
fn caret(comparator: &Comparator, version: &Version) -> bool {
    if version.major != comparator.major() {
        return false;
    }
    let Some(minor) = comparator.minor() else { return true };
    let Some(patch) = comparator.patch() else {
        return if comparator.major() > 0 {
            version.minor >= minor
        } else {
            version.minor == minor
        };
    };
    if comparator.major() > 0 {
        if version.minor != minor {
            return version.minor > minor;
        }
        if version.patch != patch {
            return version.patch > patch;
        }
    } else if minor > 0 {
        if version.minor != minor {
            return false;
        }
        if version.patch != patch {
            return version.patch > patch;
        }
    } else if version.minor != minor || version.patch != patch {
        return false;
    }
    version.pre >= *comparator.pre()
}

fn names_prerelease_of(comparator: &Comparator, version: &Version) -> bool {
    comparator.major() == version.major
        && comparator.minor() == Some(version.minor)
        && comparator.patch() == Some(version.patch)
        && !comparator.pre().is_empty()
}
