//! The rule of Reindeer, which writes the build files of Buck2
//! ([source](https://github.com/facebookincubator/reindeer/blob/12195be76a8a06d66d0b09af118269852eae5a78/src/cargo/deterministic_resolve.rs)).
//!
//! Reindeer resolves with Cargo, and it changes some requirements of the packages from a registry before that. A
//! requirement can take versions of more than one line, and versions of two lines are not compatible. With an upper
//! bound, Reindeer keeps the newest line: `>=2, <8` takes 7. Without one, such as `>=2`, the requirement takes no version
//! until a person writes a rule for it. Reindeer keeps the requirements of the tests of a package.

use subrosa::format::semver::{Comparator, Op, VersionReq};

/// The commit of Reindeer that has this rule.
pub const VERSION: &str = "Reindeer 12195be7";

/// The major, minor and patch number of a version.
type Numbers = (u64, u64, u64);

/// The number that stands for no bound.
const MAX: u64 = u64::MAX;

/// What Cargo gets in place of `req`, or `None` when Reindeer keeps `req`.
pub fn narrow(req: &str) -> Option<String> {
    let (low, high) = bounds(&VersionReq::parse(req).ok()?)?;
    if line(low) == line(high) {
        return None;
    }
    // Cargo reads no other comparator beside `*`.
    let req = if req == "*" { ">=0.0.0" } else { req };
    Some(match line(high) {
        (MAX, ..) | (0, MAX, _) | (0, 0, MAX) => format!("{req}, =0.0.0-needs-a-rule"),
        (0, 0, patch) => format!("{req}, ^0.0.{patch}"),
        (0, minor, _) => format!("{req}, ^0.{minor}"),
        (major, ..) => format!("{req}, ^{major}"),
    })
}

/// The first version of the line of a version.
fn line(version: Numbers) -> Numbers {
    match version {
        (0, 0, patch) => (0, 0, patch),
        (0, minor, _) => (0, minor, 0),
        (major, ..) => (major, 0, 0),
    }
}

/// The lowest and the highest version of `req`, or `None` when it takes none.
fn bounds(req: &VersionReq) -> Option<(Numbers, Numbers)> {
    let numbers = |item: &Comparator, rest| {
        let (minor, patch) = (item.minor().unwrap_or(rest), item.patch().unwrap_or(rest));
        (item.major(), minor, patch)
    };
    let (mut low, mut high) = ((0, 0, 0), (MAX, MAX, MAX));
    for item in req.comparators() {
        let (first, last) = (numbers(item, 0), numbers(item, MAX));
        // `<2.0.0` also takes the prereleases of 2.0.0 when a comparator names one of them.
        let prereleases = item.patch().is_some()
            && (req.comparators().iter()).any(|other| !other.pre().is_empty() && numbers(other, 0) == first);
        let (from, to) = match item.op() {
            Op::Exact | Op::Wildcard => (first, last),
            Op::GreaterEq => (first, high),
            Op::Greater if !item.pre().is_empty() => (first, high),
            Op::Greater => (after(last)?, high),
            Op::LessEq => (low, last),
            Op::Less if prereleases => (low, first),
            Op::Less => (low, before(first)?),
            Op::Tilde => (first, (last.0, last.1, MAX)),
            Op::Caret if first.0 > 0 || item.minor().is_none() => (first, (first.0, MAX, MAX)),
            Op::Caret if first.1 > 0 => (first, (0, first.1, MAX)),
            Op::Caret => (first, last),
        };
        (low, high) = (low.max(from), high.min(to));
    }
    (low <= high).then_some((low, high))
}

/// The next version.
fn after((major, minor, patch): Numbers) -> Option<Numbers> {
    if patch < MAX {
        Some((major, minor, patch + 1))
    } else if minor < MAX {
        Some((major, minor + 1, 0))
    } else {
        Some((major.checked_add(1)?, 0, 0))
    }
}

/// The version before this one.
fn before((major, minor, patch): Numbers) -> Option<Numbers> {
    if patch > 0 {
        Some((major, minor, patch - 1))
    } else if minor > 0 {
        Some((major, minor - 1, MAX))
    } else {
        Some((major.checked_sub(1)?, MAX, MAX))
    }
}
