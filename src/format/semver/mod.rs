//! Semantic versions and version requirements, with the semantics of Cargo, which the `semver` crate (1.x) defines:
//! what parses, how versions order, also by build metadata, which SemVer 2.0 ignores, and which versions a requirement
//! matches. Differential fixtures from the crates.io index (`tests/semver_fixtures.rs`) and the fuzzer pin this
//! agreement. Parse errors have byte offsets, so diagnostics can point into manifests.

mod matches;
mod parse;

use std::{cmp::Ordering, fmt};

pub use parse::{Error, ErrorKind, Part};

use crate::format::decimal;

/// A version: `major.minor.patch`, an optional prerelease, and optional
/// build metadata.
///
/// Ordering compares the numbers, then the prerelease (a version without one
/// is greater), then build metadata. Equality includes build metadata.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    /// Incompatible API changes.
    pub major: u64,
    /// Compatible additions.
    pub minor: u64,
    /// Compatible fixes.
    pub patch: u64,
    /// The prerelease, empty for a release.
    pub pre: Prerelease,
    /// Build metadata, empty if absent.
    pub build: BuildMetadata,
}

impl Version {
    /// A release version with no prerelease or build metadata.
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: Prerelease::EMPTY,
            build: BuildMetadata::EMPTY,
        }
    }

    /// Parses a version such as `1.2.3-rc.1+build.5`.
    ///
    /// # Errors
    ///
    /// Fails on anything that is not a complete SemVer 2.0 version, including
    /// surrounding whitespace, leading zeros, and numbers above `u64::MAX`.
    pub fn parse(text: &str) -> Result<Self, Error> {
        parse::version(text)
    }

    /// The group of versions Cargo treats as compatible with this one.
    pub fn compat_bucket(&self) -> Bucket {
        if self.major > 0 {
            Bucket::Major(self.major)
        } else if self.minor > 0 {
            Bucket::Minor(self.minor)
        } else {
            Bucket::Patch(self.patch)
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        if !self.build.is_empty() {
            write!(f, "+{}", self.build)?;
        }
        Ok(())
    }
}

impl fmt::Debug for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Version({self})")
    }
}

/// A compatibility group: versions in the same bucket are semver-compatible,
/// and a resolution may hold at most one version per bucket. Buckets order as
/// their versions do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bucket {
    /// `0.0.patch`: every patch is its own bucket.
    Patch(u64),
    /// `0.minor.*` for `minor > 0`.
    Minor(u64),
    /// `major.*.*` for `major > 0`.
    Major(u64),
}

impl Bucket {
    /// Parses the spelling of [`Bucket`]'s display: `1`, `0.9`, or `0.0.3`. `None` for any other text, also for a
    /// number with a leading zero.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '.');
        match (decimal(parts.next()?)?, parts.next(), parts.next()) {
            (major @ 1.., None, None) => Some(Self::Major(major)),
            (0, Some(minor), None) => decimal(minor).filter(|&n| n > 0).map(Self::Minor),
            (0, Some("0"), Some(patch)) => decimal(patch).map(Self::Patch),
            _ => None,
        }
    }
}

impl fmt::Display for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Major(major) => write!(f, "{major}"),
            Self::Minor(minor) => write!(f, "0.{minor}"),
            Self::Patch(patch) => write!(f, "0.0.{patch}"),
        }
    }
}

/// A prerelease such as `alpha.1`: dot-separated identifiers of ASCII
/// letters, digits, and hyphens, with no leading zeros in numeric ones.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Prerelease(Option<Box<str>>);

/// Build metadata such as `git.1a2b3c`: dot-separated identifiers of ASCII
/// letters, digits, and hyphens.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct BuildMetadata(Option<Box<str>>);

impl Prerelease {
    /// No prerelease.
    pub const EMPTY: Self = Self(None);

    /// The prerelease text, empty for a release.
    pub fn as_str(&self) -> &str {
        self.0.as_deref().unwrap_or_default()
    }

    /// Whether this is a release.
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    fn from_parsed(text: &str) -> Self {
        Self((!text.is_empty()).then(|| text.into()))
    }
}

impl BuildMetadata {
    /// No build metadata.
    pub const EMPTY: Self = Self(None);

    /// The build metadata text, empty if absent.
    pub fn as_str(&self) -> &str {
        self.0.as_deref().unwrap_or_default()
    }

    /// Whether there is no build metadata.
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    fn from_parsed(text: &str) -> Self {
        Self((!text.is_empty()).then(|| text.into()))
    }
}

impl Ord for Prerelease {
    /// SemVer 2.0 precedence. A release is greater than any prerelease. Numeric
    /// identifiers compare as numbers, and below alphanumeric ones. When each
    /// shared identifier is equal, the longer list is greater.
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_empty(), other.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => compare_identifiers(self.as_str(), other.as_str(), |a, b| {
                // No leading zeros, so the longer number is the larger one.
                a.len().cmp(&b.len()).then_with(|| a.cmp(b))
            }),
        }
    }
}

impl PartialOrd for Prerelease {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BuildMetadata {
    /// The order of Cargo for build metadata, which SemVer itself ignores. It
    /// is the order of prerelease identifiers, but numeric identifiers can have
    /// leading zeros. Such an identifier comes after the same value without
    /// them.
    fn cmp(&self, other: &Self) -> Ordering {
        compare_identifiers(self.as_str(), other.as_str(), |a, b| {
            let (a_value, b_value) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
            a_value
                .len()
                .cmp(&b_value.len())
                .then_with(|| a_value.cmp(b_value))
                .then_with(|| a.len().cmp(&b.len()))
        })
    }
}

impl PartialOrd for BuildMetadata {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compares dot-separated identifier lists, using `numeric` when both sides
/// of a pair are all digits.
fn compare_identifiers(a: &str, b: &str, numeric: impl Fn(&str, &str) -> Ordering) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let mut right = b.split('.');
    for left in a.split('.') {
        let Some(right) = right.next() else {
            return Ordering::Greater;
        };
        let is_numeric = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        let ordering = match (is_numeric(left), is_numeric(right)) {
            (true, true) => numeric(left, right),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => left.cmp(right),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    if right.next().is_none() {
        Ordering::Equal
    } else {
        Ordering::Less
    }
}

impl fmt::Display for Prerelease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Prerelease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Prerelease({:?})", self.as_str())
    }
}

impl fmt::Display for BuildMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for BuildMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BuildMetadata({:?})", self.as_str())
    }
}

/// A requirement such as `^1.2, <1.9`: every comparator must match.
/// No comparators (`*`) matches every release.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct VersionReq {
    comparators: Vec<Comparator>,
}

impl VersionReq {
    /// `*`: any release.
    pub const STAR: Self = Self {
        comparators: Vec::new(),
    };

    /// Parses a requirement such as `>=1.2.3, <2` or `~0.4`.
    ///
    /// # Errors
    ///
    /// Fails on anything Cargo rejects, with the byte offset of the problem.
    pub fn parse(text: &str) -> Result<Self, Error> {
        parse::version_req(text)
    }

    /// The heap bytes that the requirement owns.
    pub(crate) fn allocated(&self) -> usize {
        self.comparators.capacity() * size_of::<Comparator>()
            + self
                .comparators
                .iter()
                .map(|item| item.pre().as_str().len())
                .sum::<usize>()
    }

    /// The comparators, all of which must match.
    pub fn comparators(&self) -> &[Comparator] {
        &self.comparators
    }

    /// Whether `version` satisfies every comparator. A prerelease version
    /// matches only if some comparator names the same `major.minor.patch`
    /// with a prerelease, so prereleases are never picked up by accident.
    pub fn matches(&self, version: &Version) -> bool {
        matches::req(self, version)
    }

    /// Whether each comparator holds for this installed version, including a prerelease of a later compiler.
    /// Advisory checks compare installed versions without the resolver's opt-in for a prerelease.
    pub(crate) fn contains_installed(&self, version: &Version) -> bool {
        self.comparators
            .iter()
            .all(|comparator| matches::comparator_matches(comparator, version))
    }

    /// Whether the requirement names its versions exactly: it has a comparator, and each one is `=`. `*` has none, so
    /// it takes each release and is not exact.
    pub fn is_exact(&self) -> bool {
        !self.comparators.is_empty() && self.comparators.iter().all(|comparator| comparator.op == Op::Exact)
    }

    /// The requirement `text`, which takes `version`, raised to the lower bound `version`.
    /// One caret or tilde comparator becomes `version` with its operator where that keeps its upper bound: `1` and
    /// 1.2.3 give `1.2.3`, and `~1.2` and 1.2.5 give `~1.2.5`. An exact requirement stays, and so does one whose lower
    /// bound is `version`: `1` and 1.0.0 give `1`. Each other requirement keeps its comparators and gains `>=` and
    /// `version`: `~1` and 1.4.0 give `~1, >=1.4.0`. A text that does not parse stays.
    #[must_use]
    pub fn raise(text: &str, version: &Version) -> String {
        let (Ok(requirement), text) = (Self::parse(text), text.trim()) else {
            return text.to_owned();
        };
        let bound = Version {
            build: BuildMetadata::EMPTY,
            ..version.clone()
        };
        if let [comparator] = requirement.comparators() {
            let full = (bound.major, Some(bound.minor), Some(bound.patch));
            let given = (comparator.major, comparator.minor(), comparator.patch());
            let lowest = (given.0, given.1.unwrap_or(0), given.2.unwrap_or(0), comparator.pre());
            match comparator.op {
                Op::Exact => return text.to_owned(),
                Op::Caret | Op::Tilde | Op::GreaterEq | Op::Wildcard
                    if lowest == (bound.major, bound.minor, bound.patch, &bound.pre) =>
                {
                    return text.to_owned();
                }
                Op::Caret if prefix(Op::Caret, given) == prefix(Op::Caret, full) => {
                    let caret = if text.starts_with('^') { "^" } else { "" };
                    return format!("{caret}{bound}");
                }
                Op::Tilde if prefix(Op::Tilde, given) == prefix(Op::Tilde, full) => return format!("~{bound}"),
                _ => {}
            }
        }
        match requirement.comparators.is_empty() {
            true => format!(">={bound}"),
            false => format!("{text}, >={bound}"),
        }
    }
}

/// The components that determine the upper bound of a caret or tilde requirement.
fn prefix(op: Op, (major, minor, patch): (u64, Option<u64>, Option<u64>)) -> (u64, Option<u64>, Option<u64>) {
    match (op, major, minor) {
        (Op::Caret, 1.., _) => (major, None, None),
        (Op::Caret, 0, Some(0)) => (0, Some(0), patch),
        _ => (major, minor, None),
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.comparators.is_empty() {
            return f.write_str("*");
        }
        for (index, comparator) in self.comparators.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{comparator}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VersionReq({self})")
    }
}

/// One operator applied to a possibly partial version. Only
/// [`VersionReq::parse`] builds one, and [`Precision`] makes its parts
/// consistent: a patch only with a minor, a prerelease only with a patch.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Comparator {
    op: Op,
    major: u64,
    precision: Precision,
}

/// How much of a version a comparator gives after the major.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Precision {
    /// `1`
    Major,
    /// `1.2`
    Minor(u64),
    /// `1.2.3`, possibly with a prerelease (`1.2.3-rc.1`).
    Patch {
        /// The minor version.
        minor: u64,
        /// The patch version.
        patch: u64,
        /// The prerelease, empty for a release.
        pre: Prerelease,
    },
}

/// The prerelease of a comparator that gives none.
static NO_PRERELEASE: Prerelease = Prerelease::EMPTY;

impl Comparator {
    /// The operator.
    pub fn op(&self) -> Op {
        self.op
    }

    /// The major version.
    pub fn major(&self) -> u64 {
        self.major
    }

    /// The minor version, if given.
    pub fn minor(&self) -> Option<u64> {
        match self.precision {
            Precision::Major => None,
            Precision::Minor(minor) | Precision::Patch { minor, .. } => Some(minor),
        }
    }

    /// The patch version, if given.
    pub fn patch(&self) -> Option<u64> {
        match self.precision {
            Precision::Patch { patch, .. } => Some(patch),
            _ => None,
        }
    }

    /// The prerelease, empty unless a patch is given with one.
    pub fn pre(&self) -> &Prerelease {
        match &self.precision {
            Precision::Patch { pre, .. } => pre,
            _ => &NO_PRERELEASE,
        }
    }
}

impl fmt::Display for Comparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.op.symbol())?;
        write!(f, "{}", self.major)?;
        match &self.precision {
            Precision::Patch { minor, patch, pre } => {
                write!(f, ".{minor}.{patch}")?;
                if !pre.is_empty() {
                    write!(f, "-{pre}")?;
                }
            }
            Precision::Minor(minor) => {
                write!(f, ".{minor}")?;
                if self.op == Op::Wildcard {
                    f.write_str(".*")?;
                }
            }
            Precision::Major if self.op == Op::Wildcard => f.write_str(".*")?,
            Precision::Major => {}
        }
        Ok(())
    }
}

impl fmt::Debug for Comparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Comparator({self})")
    }
}

/// A comparison operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    /// `=1.2.3`: exactly this version (or any, for omitted parts).
    Exact,
    /// `>1.2.3`
    Greater,
    /// `>=1.2.3`
    GreaterEq,
    /// `<1.2.3`
    Less,
    /// `<=1.2.3`
    LessEq,
    /// `~1.2.3`: patch updates only (minor too when only major is given).
    Tilde,
    /// `^1.2.3` or bare `1.2.3`: updates that keep the leftmost nonzero part.
    Caret,
    /// `1.*` or `1.2.x`: any version with the given leading parts.
    Wildcard,
}

impl Op {
    fn symbol(self) -> &'static str {
        match self {
            Self::Exact => "=",
            Self::Greater => ">",
            Self::GreaterEq => ">=",
            Self::Less => "<",
            Self::LessEq => "<=",
            Self::Tilde => "~",
            Self::Caret => "^",
            Self::Wildcard => "",
        }
    }
}

#[cfg(test)]
mod tests;
