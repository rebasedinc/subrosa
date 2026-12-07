//! The invariants of a package beside its unused dependencies, each one its own row, and the
//! duplicates of each lock. A lint row reads the retained diagnostics of one lint. A build row reads which units of each
//! context have a producer. It starts no compiler.

use std::fmt::Write as _;

use super::{Coverage, Kind, Known, unused::Context};
use crate::{diagnostic::Diagnostic, plan::Unit};

/// What a row finds: its message, its place, and its fix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// The message.
    pub message: String,
    /// The first primary span, as rustc names it: `file:line:column`.
    pub place: Option<String>,
    /// The replacement text of the first machine-applicable suggestion of rustc, or the help of a finding of subrosa.
    pub fix: Option<String>,
}

/// One invariant of one package, or of one lock.
#[derive(Clone, Debug)]
pub struct Row {
    /// The invariant: `undeclared-cfgs`, `unreachable-pub`, `feature-contexts`, `msrv`, `private-dependencies`, or
    /// `duplicate-versions`.
    pub invariant: &'static str,
    /// The package name. Empty for a row of a lock.
    pub package: String,
    /// The lock file of a row of a lock.
    pub lock: Option<String>,
    /// The `[lints]` level of its lint, or the `[policy] duplicates` of a lock. `None` takes the default of rustc, or has
    /// no level.
    pub level: Option<&'static str>,
    /// Whether the row checks nothing: its lint is at the level `allow`, or the package makes no such promise.
    pub off: bool,
    /// How much of the invariant the facts cover. A source attribute can allow a lint, so a lint row has at most
    /// `partial` coverage.
    pub coverage: Coverage,
    /// Each distinct finding, in the order of the contexts and their units.
    pub findings: Vec<Finding>,
    /// The missing work that leaves the coverage incomplete.
    pub missing: Vec<String>,
}

/// The row `invariant` of the lint whose facts are of `kind`, for `package` at the `[lints]` level `level`: each
/// distinct retained diagnostic of a unit of the package in `contexts`, its required contexts. `off` turns the row off.
#[must_use]
pub fn lint(
    (invariant, kind): (&'static str, Kind),
    (package, level, off): (&str, Option<&'static str>, bool),
    contexts: &[Context<'_>],
) -> Row {
    let mut row = Row::new(invariant, package, (level, off));
    row.coverage = Coverage::Partial;
    if off {
        return row;
    }
    for context in contexts {
        let mut lacking = Vec::new();
        for (unit, known) in required(context).filter(|(unit, _)| context.names.text(unit.package) == package) {
            if known.record.producer.is_none() {
                lacking.push(unit);
            }
            for diagnostic in known.diagnostics(kind) {
                let finding = Finding {
                    message: diagnostic.message(),
                    place: (diagnostic.primary()).map(|span| format!("{}:{}:{}", span.file, span.line, span.column)),
                    fix: (diagnostic.suggestions().first())
                        .and_then(|edits| edits.first())
                        .map(|edit| edit.replacement.clone()),
                };
                if !row.findings.contains(&finding) {
                    row.findings.push(finding);
                }
            }
        }
        row.missing.extend(missing(context, &lacking));
    }
    if !row.missing.is_empty() {
        row.coverage = Coverage::Missing;
    }
    row
}

/// The row `invariant` of `package` over `contexts`: `passed` when each unit of a member in each of them has a producer.
/// A failed compile leaves no producer, so the check of each context, not this row, names a failure.
#[must_use]
pub fn built(invariant: &'static str, package: &str, contexts: &[Context<'_>]) -> Row {
    let mut row = Row::new(invariant, package, (None, false));
    for context in contexts {
        let lacking: Vec<&Unit> = required(context)
            .filter(|(unit, known)| unit.member() && known.record.producer.is_none())
            .map(|(unit, _)| unit)
            .collect();
        row.missing.extend(missing(context, &lacking));
    }
    if !row.missing.is_empty() {
        row.coverage = Coverage::Missing;
    }
    row
}

/// The row of the feature contexts of `package` over `contexts` ([`built`]), with the features that `features` gives.
/// Each unused feature is a finding. Each feature that the plans cannot show leaves the row unverified, with
/// its reason.
#[must_use]
pub fn features(package: &str, contexts: &[Context<'_>], features: &crate::plan::Features) -> Row {
    let mut row = built("feature-contexts", package, contexts);
    for unused in features.unused.iter().filter(|(owner, _)| owner == package) {
        let diagnostic = crate::plan::unused_feature(unused);
        row.findings.push(Finding {
            message: diagnostic.message.clone(),
            place: None,
            fix: diagnostic.help.first().cloned(),
        });
    }
    for (_, feature, reason) in features.unverified.iter().filter(|(owner, ..)| owner == package) {
        row.missing.push(format!("feature `{feature}`: {reason}"));
    }
    if !row.missing.is_empty() {
        row.coverage = Coverage::Missing;
    }
    row
}

/// The row of the private dependencies of `package`: no type of a `[deps]` entry that is not `public`
/// leaks into its public API. Only rustc with `--extern priv:` checks it, which no lowering passes, so a package with
/// such an entry stays unverified, with the cause on each of its `toolchains`, by name, each with whether it is nightly.
/// A package with no such entry passes.
#[must_use]
pub fn private(package: &str, private: bool, toolchains: &[(String, bool)]) -> Row {
    let mut row = Row::new("private-dependencies", package, (None, false));
    if private {
        row.coverage = Coverage::Missing;
        row.missing = (toolchains.iter())
            .map(|(toolchain, nightly)| match nightly {
                true => format!(
                    "subrosa gives toolchain `{toolchain}` no `--extern priv:`, so it checks no private dependency"
                ),
                false => format!(
                    "toolchain `{toolchain}` checks no private dependency: `--extern priv:` needs a nightly compiler"
                ),
            })
            .collect();
    }
    row
}

/// Each unit of `context` with its facts, but a crate for a nightly compiler on another toolchain, which no required
/// context compiles.
fn required<'c>(context: &'c Context<'_>) -> impl Iterator<Item = (&'c Unit, &'c Known)> {
    let units = context.units.units.iter().zip(context.known).zip(context.nightly);
    units.filter(|(_, nightly)| nightly.is_none()).map(|(unit, _)| unit)
}

/// The missing work of `context` when the units `lacking` have no producer: the first one, and how many others.
fn missing(context: &Context<'_>, lacking: &[&Unit]) -> Option<String> {
    let first = super::unused::described(context.names, lacking.first()?);
    let label = context.label;
    Some(match lacking.len() {
        1 => format!("context `{label}` needs the producer of {first}"),
        2 => format!("context `{label}` needs the producer of {first} and of 1 other unit"),
        count => format!(
            "context `{label}` needs the producer of {first} and of {} other units",
            count - 1
        ),
    })
}

impl Row {
    /// A row with complete coverage and nothing found.
    #[must_use]
    pub fn new(invariant: &'static str, package: &str, (level, off): (Option<&'static str>, bool)) -> Self {
        Self {
            invariant,
            package: package.to_owned(),
            lock: None,
            level,
            off,
            coverage: Coverage::Complete,
            findings: Vec::new(),
            missing: Vec::new(),
        }
    }

    /// The result for people and records: `off`, `violated`, `unverified`, or `passed`. `passed` needs complete
    /// coverage. No exit status reads it.
    #[must_use]
    pub fn result(&self) -> &'static str {
        match () {
            () if self.off => "off",
            () if !self.findings.is_empty() => "violated",
            () if self.coverage == Coverage::Complete && self.missing.is_empty() => "passed",
            () => "unverified",
        }
    }

    /// SR4023 for a violated row of cfgs, and SR4024 for a violated row of visibility: an error at the `[lints]` level
    /// `deny` or `forbid`, else a warning, as rustc reports the lint. Each note names a finding and its fix. The other
    /// rows give none.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let package = &self.package;
        let (code, message, help) = match self.invariant {
            "undeclared-cfgs" => (
                "SR4023",
                format!("conditions of package `{package}` name cfgs that it does not declare"),
                "declare each name in the `[cfg]` of the package, or remove the condition",
            ),
            "unreachable-pub" => (
                "SR4024",
                format!("package `{package}` has `pub` items that no other crate can reach"),
                "give each item the visibility that rustc suggests, or remove the item",
            ),
            // The check of each context reports the failures of the other rows.
            _ => return Vec::new(),
        };
        if self.result() != "violated" {
            return Vec::new();
        }
        let mut diagnostic = match self.level {
            Some("deny" | "forbid") => Diagnostic::error(code, message),
            _ => Diagnostic::warning(code, message),
        };
        for Finding { message, place, fix } in &self.findings {
            let mut note = match place {
                Some(place) => format!("`{place}`: {message}"),
                None => message.clone(),
            };
            if let Some(fix) = fix {
                write!(note, ". Fix: `{fix}`").unwrap_or_default();
            }
            diagnostic = diagnostic.note(note);
        }
        vec![diagnostic.help(help)]
    }
}
