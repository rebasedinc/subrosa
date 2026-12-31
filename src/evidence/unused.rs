//! The unused-dependency invariant: one check of each first-party package across each required crate
//! and context. It reads the plan and the retained facts of each context. It starts no compiler.

use std::fmt::Write as _;

use super::{Coverage, Kind, Known};
use crate::{
    diagnostic::Diagnostic,
    format::cfg::Condition,
    model::{Id, Interner, Sym},
    plan::{Cause, Input, Role, Unit, Units},
    project::{CrateKind, DepClass},
};

/// A dependency entry of a package. Its fields identify a finding, and a later baseline entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// `deps`, `test-deps`, or `build-deps`.
    pub class: DepClass,
    /// The crate whose own `deps` declare it. `None` for a table of the package.
    pub krate: Option<(String, CrateKind)>,
    /// The name that the code uses.
    pub alias: String,
    /// The condition of the entry. `None` for an entry that applies on each target.
    pub when: Option<Condition>,
}

/// The plan and the retained facts of one required context.
#[derive(Debug)]
pub struct Context<'a> {
    /// The package and the policy label of the context.
    pub label: &'a str,
    /// The units of its request.
    pub units: &'a Units,
    /// The names that its units hold.
    pub names: &'a Interner,
    /// The facts of each unit, in the order of `units`.
    pub known: &'a [Known],
    /// Each attribute of the crate prelude of each unit that names `unused_crate_dependencies`, in the order of
    /// `units`. A compile with one leaves that lint to rustc, so it keeps no record (owner decision of 2026-11-04).
    /// On a toolchain with no record, the toolchain is the cause, so each unit has none.
    pub owned: &'a [Vec<String>],
    /// The `#![feature(..)]` attribute of each root unit whose crate needs a nightly compiler, which the toolchain is
    /// not, in the order of `units`. No required context compiles such a crate.
    pub nightly: &'a [Option<String>],
}

/// A dependency entry, with what the planner reads of it to decide where it applies.
#[derive(Debug)]
pub struct Declared {
    /// The entry.
    pub entry: Entry,
    /// Whether it supplies built files. No alias observes the use of a built file.
    pub files: bool,
    /// The entry can move unchanged to the test table, and the query covers the required targets and compilers.
    pub test_scope: bool,
    /// Whether its condition can hold on the facts of each role: the host, then the target.
    pub admits: [bool; 2],
    /// The features that enable an optional entry with `dep:`. `None` for an entry that is not optional.
    pub enabling: Option<Vec<String>>,
}

/// A first-party package and each of its dependency entries on another package.
#[derive(Debug)]
pub struct Package<'a> {
    /// The package name.
    pub name: &'a str,
    /// Each entry.
    pub entries: Vec<Declared>,
    /// Its declared features, but `default`.
    pub features: Vec<String>,
    /// Whether the doctests of its library run. The toolchain keeps no record of the dependencies that doctests use.
    pub doctests: bool,
    /// The name of each of its fuzz crates, which no required context compiles.
    pub fuzz: Vec<String>,
    /// Each alias of an entry of the package that a source of the package names (`project::Named`), when it has a fuzz
    /// crate: the alias with `_` for `-` stands for the library of an entry that no required crate links.
    pub sourced: Vec<String>,
    /// Each alias that an entry of `[policy.allow] unused-dependencies` of the package keeps, with that entry.
    pub allowed: Vec<(String, &'a crate::project::Allowance)>,
}

/// SR4016 for the packages of `checked` whose one missing work is a compile that left no result
/// ([`Checked::unbuilt`]): one diagnostic for all of them, because one failed compile leaves each package that it
/// reaches unverified, and its own error says why. `None` with no such package. It is a warning when each such package
/// sets the lint to `warn`.
#[must_use]
pub fn unbuilt<'c>(checked: impl IntoIterator<Item = &'c Checked>) -> Option<Diagnostic> {
    let packages: Vec<&Checked> = checked.into_iter().filter(|checked| checked.unbuilt()).collect();
    let names: Vec<String> = packages
        .iter()
        .map(|checked| format!("`{}`", checked.package))
        .collect();
    let message = match names.as_slice() {
        [] => return None,
        [name] => format!("unused dependencies of package {name} are unverified"),
        names => format!("unused dependencies of {} packages are unverified", names.len()),
    };
    let diagnostic = match packages.iter().all(|checked| checked.level == Some("warn")) {
        true => Diagnostic::warning("SR4016", message),
        false => Diagnostic::error("SR4016", message),
    };
    let note = match names.len() {
        1 => "a compile of a required context left no result".to_owned(),
        _ => format!(
            "a compile of a required context of each left no result: {}",
            names.join(", ")
        ),
    };
    Some(
        diagnostic
            .note(note)
            .help("correct each failure of this check, then repeat the required check"),
    )
}

/// The answer of the invariant for one package, with what its report names.
#[derive(Debug)]
pub struct Checked {
    /// The package name.
    pub package: String,
    /// The toolchain of its contexts, by name.
    pub toolchain: String,
    /// Whether the compiles of that toolchain keep a record of unused externs: from 1.79.
    pub records: bool,
    /// Its `[lints]` level of `unused_crate_dependencies`. `None` gives errors, as `deny` does.
    pub level: Option<&'static str>,
    /// The answer. `allow` gives an empty one.
    pub answer: Answer,
}

/// What the fix of an unused entry does (owner decision of 2026-11-03).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// No crate and no doctest can use the entry.
    Remove,
    /// A doctest that no fact covers can still use the `[deps]` entry. `[test-deps]` keeps it for the doctests alone.
    MoveToTestDeps,
}

/// An entry that each required consumer leaves unused.
#[derive(Debug)]
pub struct Unused {
    /// The entry.
    pub entry: Entry,
    /// The extern name of its links.
    pub name: String,
    /// Each consumer that confirms it.
    pub causes: Vec<String>,
    /// What its fix does.
    pub fix: Fix,
    /// Whether a fuzz crate receives it, so a source that names its extern name can be that of the fuzz crate.
    pub fuzzed: bool,
}

/// The result of the invariant for one package.
#[derive(Debug, Default)]
pub struct Answer {
    /// Each entry that each required consumer leaves unused.
    pub unused: Vec<Unused>,
    /// Each entry whose only use enables features of a package that another edge reaches, with each feature.
    pub features: Vec<(Entry, Vec<String>)>,
    /// A test uses the entry and each production consumer confirms nonuse. This advice changes no check or fix.
    pub test_only: Vec<(Entry, Vec<String>)>,
    /// Each `deps` entry of a fuzz crate, and each entry that a fuzz crate receives, that a source of the package names,
    /// and that no required consumer uses. It is outside the invariant, because no required context compiles a fuzz
    /// crate.
    pub fuzz: Vec<Entry>,
    /// The missing work that leaves an entry unknown.
    pub missing: Vec<String>,
    /// Each line of `missing` that names a compile that left no result. The failure of that compile, or the context
    /// that did not run, says why.
    pub unbuilt: Vec<String>,
    /// Each `[test-deps]` entry whose one unknown consumer is the doctests. It does not fail the check.
    pub doctests: Vec<Entry>,
    /// Each entry whose condition no required context meets. It does not fail the check.
    pub unmet: Vec<Entry>,
    /// Each entry whose only unknown consumers name the owned lint in their crate prelude. It does not fail the check.
    pub attributed: Vec<Entry>,
    /// Each consumer of an entry of `attributed` that names the owned lint, with its attribute.
    pub attributes: Vec<String>,
    /// Each entry whose only unknown consumers need a nightly compiler, which the toolchain is not. It does not fail the
    /// check.
    pub nightly: Vec<Entry>,
    /// Each consumer of an entry of `nightly`, with the attribute that needs that compiler.
    pub unstable: Vec<String>,
    /// Each entry with no use in the required contexts, while they leave a declared feature unchecked. Code under that
    /// feature can use it. It does not fail the check.
    pub outside: Vec<Entry>,
    /// The declared features that no required context enables, then those that each one enables, when `outside` has an
    /// entry.
    pub unchecked: Vec<String>,
    /// Each entry that no required consumer uses, while a source of its package names its crate, with that place below
    /// the root. Code that no required context compiles can use it there, such as a module under the `cfg` of another
    /// target. It does not fail the check.
    pub named: Vec<(Unused, String)>,
    /// Each entry with no use that an allowance keeps, with the reason of the allowance. It does not fail the check.
    pub allowed: Vec<(Entry, String)>,
    /// Each alias that an allowance keeps, while no entry of it is left with no use. Its fix removes the alias from the
    /// allowance.
    pub stale: Vec<Stale>,
    /// Whether the project has no package of the name: only an allowance names it, and each of its aliases is stale.
    pub absent: bool,
}

/// An alias that an allowance keeps, while the package declares no entry of it with no use.
#[derive(Debug)]
pub struct Stale {
    /// The alias.
    pub alias: String,
    /// Whether the package declares an entry of it on another package. Then each such entry has a use.
    pub declared: bool,
    /// Whether `sr import` wrote the allowance: its reason starts with `imported`. A tool that has no compiler facts
    /// keeps more entries than subrosa needs, so such a stale alias fails no check, as for an imported duplicate.
    pub imported: bool,
    /// An entry of the alias that a crate links, with its extern name and the reason of the allowance. A use that no
    /// source of the package writes comes from code that a macro or a build script generates, so another target can
    /// leave the entry unused and need the allowance. Such an alias is stale only while a source names its crate
    /// ([`Answer::kept`]).
    pub linked: Option<(Entry, String, String)>,
}

/// Checks each entry of `package` over `contexts`, its required contexts.
/// One validated use preserves an entry. A planner need for built files or a feature edge preserves it too.
/// Confirmation needs a consumer, and complete facts from each consumer that all leave the alias unused.
#[must_use]
pub fn check(package: &Package<'_>, contexts: &[Context<'_>]) -> Answer {
    let mut answer = Answer::default();
    let unchecked = unchecked(package, contexts);
    let mut linked: Vec<(Entry, String, String)> = Vec::new();
    // The planner keeps an entry that supplies built files through its `File` input.
    for Declared {
        entry,
        admits,
        enabling,
        test_scope,
        ..
    } in package.entries.iter().filter(|declared| !declared.files)
    {
        let (mut used, mut confirms, mut missing, mut features) = (false, Vec::new(), Vec::new(), Vec::new());
        let (mut attributes, mut unstable) = (Vec::new(), Vec::new());
        let mut candidate = *test_scope && unchecked.is_empty();
        let mut witness = None;
        let mut name = String::new();
        let mut served = [false; 2];
        for context in contexts {
            let (units, names) = (&context.units.units, context.names);
            let own = names.get(package.name.as_bytes());
            let label = context.label;
            let mut production = false;
            let facts = context.known.iter().zip(context.owned).zip(context.nightly);
            // Clippy reads a crate that another unit of the context compiles.
            for (unit, ((known, owned), nightly)) in units.iter().zip(facts).filter(|(unit, _)| unit.role != Role::Lint)
            {
                if Some(unit.package) != own {
                    features.extend(enabled(context, unit, (package.name, &entry.alias)));
                    continue;
                }
                if !serves(names, unit, entry) {
                    continue;
                }
                let role = usize::from(unit.role == Role::Target);
                served[role] = true;
                // The planner links the entry only where its condition can hold, and an optional entry only where a
                // feature enables it with `dep:`. A link of its alias elsewhere comes from another entry.
                let enabled = enabling.as_ref().is_none_or(|enabling| {
                    (unit.features.iter()).any(|&(feature, _)| enabling.iter().any(|name| name == names.text(feature)))
                });
                if !admits[role] || !enabled {
                    continue;
                }
                let Some(alias) = link(units, names, unit, (package.name, &entry.alias)) else {
                    candidate = false;
                    continue;
                };
                let test = DepClass::Test.serves(unit.kind, unit.harness);
                let consumer = described(names, unit);
                name.clone_from(&alias);
                if let Some(attribute) = nightly {
                    unstable.push(format!(
                        "{consumer} needs a nightly compiler for `{attribute}`, so no required context compiles it"
                    ));
                } else if known.record.producer.is_none() {
                    let line = format!("context `{label}` needs the producer of {consumer}");
                    if !answer.unbuilt.contains(&line) {
                        answer.unbuilt.push(line.clone());
                    }
                    missing.push(line);
                } else if known.coverage(Kind::UnusedExterns) != Coverage::Complete && !owned.is_empty() {
                    attributes.extend(owned.iter().map(|attribute| {
                        format!("{consumer} names the lint in `{attribute}`, so it keeps no record of unused externs")
                    }));
                } else if known.coverage(Kind::UnusedExterns) != Coverage::Complete {
                    missing.push(format!(
                        "context `{label}` needs a record of unused externs from {consumer}"
                    ));
                } else if known.unused().is_some_and(|unused| unused.contains(&alias)) {
                    production |= !test;
                    confirms.push(format!(
                        "{consumer} confirms unused alias `{alias}` in context `{label}`"
                    ));
                } else {
                    used = true;
                    candidate &= test && known.unused().is_some();
                    if candidate && witness.is_none() {
                        witness = Some(format!("{consumer} uses alias `{alias}` in context `{label}`"));
                    }
                }
            }
            candidate &= production;
        }
        if used {
            if let Some((_, allowance)) = (package.allowed.iter()).find(|(alias, _)| *alias == entry.alias) {
                linked.push((entry.clone(), name, allowance.reason.clone()));
            } else if candidate
                && features.is_empty()
                && missing.is_empty()
                && attributes.is_empty()
                && unstable.is_empty()
                && let Some(witness) = witness
                && package
                    .entries
                    .iter()
                    .filter(|d| d.entry.alias == entry.alias)
                    .nth(1)
                    .is_none()
            {
                confirms.push(witness);
                answer.test_only.push((entry.clone(), confirms));
            }
            continue;
        }
        if !features.is_empty() {
            answer.features.push((entry.clone(), features));
            continue;
        }
        // An allowance keeps an entry with no use, also one whose use is unknown.
        if let Some((_, allowance)) = (package.allowed.iter()).find(|(alias, _)| *alias == entry.alias) {
            answer.allowed.push((entry.clone(), allowance.reason.clone()));
            continue;
        }
        // The own `deps` of a fuzz crate serve that crate alone, which no required context compiles.
        if entry.krate.as_ref().is_some_and(|(_, kind)| *kind == CrateKind::Fuzz) {
            answer.fuzz.push(entry.clone());
            continue;
        }
        // A fuzz crate receives each `[deps]` and `[test-deps]` entry of its package, and a source that names the crate
        // of the entry can be its own. With no link of a required crate, the alias stands for the extern name. Else
        // [`Answer::named`] reads the extern name of the links.
        let fuzzed = entry.krate.is_none() && entry.class != DepClass::Build && !package.fuzz.is_empty();
        let sourced = fuzzed && name.is_empty() && package.sourced.contains(&entry.alias);
        // The doctests receive `[deps]` and `[test-deps]`, also with `test = false`. A `[deps]` entry that they alone
        // could use moves to `[test-deps]`. A `[test-deps]` entry stays unverified without failing, also with no other
        // consumer. A `[build-deps]` entry serves the build script alone, so no doctest can use it.
        let fix = match package.doctests && entry.class == DepClass::Normal {
            true => Fix::MoveToTestDeps,
            false => Fix::Remove,
        };
        // The planner links the entry only to a crate where its condition holds. Thus the contexts that meet it decide
        // the entry, and an entry with no such context fails no check. A proc macro and a build script run on the host.
        // With no crate that the entry serves, the role of its table stands in.
        let met = match served {
            [false, false] => admits[usize::from(entry.class != DepClass::Build)],
            served => (served.into_iter().zip(*admits)).any(|(served, admits)| served && admits),
        };
        if missing.is_empty() && confirms.is_empty() && !met {
            answer.unmet.push(entry.clone());
        } else if missing.is_empty() && !attributes.is_empty() {
            answer.attributed.push(entry.clone());
            for attribute in attributes {
                if !answer.attributes.contains(&attribute) {
                    answer.attributes.push(attribute);
                }
            }
        } else if missing.is_empty() && !unstable.is_empty() {
            answer.nightly.push(entry.clone());
            for consumer in unstable {
                if !answer.unstable.contains(&consumer) {
                    answer.unstable.push(consumer);
                }
            }
        } else if missing.is_empty() && package.doctests && entry.class == DepClass::Test {
            answer.doctests.push(entry.clone());
        } else if missing.is_empty() && !unchecked.is_empty() {
            answer.outside.push(entry.clone());
            answer.unchecked.clone_from(&unchecked);
        } else if missing.is_empty() && sourced {
            answer.fuzz.push(entry.clone());
        } else if missing.is_empty() && confirms.is_empty() {
            missing.push(format!("no required crate receives entry `{}`", entry.alias));
        } else if missing.is_empty() {
            answer.unused.push(Unused {
                entry: entry.clone(),
                name,
                causes: confirms,
                fix,
                fuzzed,
            });
        }
        for missing in missing {
            if !answer.missing.contains(&missing) {
                answer.missing.push(missing);
            }
        }
    }
    for (alias, allowance) in &package.allowed {
        if !answer.allowed.iter().any(|(entry, _)| entry.alias == *alias) {
            answer.stale.push(Stale {
                alias: alias.clone(),
                declared: package.entries.iter().any(|declared| declared.entry.alias == *alias),
                imported: allowance.imported(),
                linked: (linked.iter()).find(|(entry, ..)| entry.alias == *alias).cloned(),
            });
        }
    }
    answer
}

/// Whether `entry` serves `unit`: its table applies to the crate, and its crate scope names it.
fn serves(names: &Interner, unit: &Unit, entry: &Entry) -> bool {
    match &entry.krate {
        Some((name, kind)) => names.text(unit.krate) == name && kind.matches(unit.kind),
        None => entry.class.serves(unit.kind, unit.harness),
    }
}

/// A note for each declared feature of `package` that no required context checks on, and for each that none checks
/// off, from the features of the units of the package. Code under such a feature compiles in no context. Empty when
/// the contexts check each feature both ways, as the policy `each` does.
fn unchecked(package: &Package<'_>, contexts: &[Context<'_>]) -> Vec<String> {
    let mut states = [Vec::new(), Vec::new()];
    for feature in &package.features {
        let mut seen = [false; 2];
        for context in contexts {
            let units = context.units.units.iter();
            for unit in units.filter(|unit| context.names.text(unit.package) == package.name) {
                let on = (unit.features.iter()).any(|&(name, _)| context.names.text(name) == *feature);
                seen[usize::from(on)] = true;
            }
        }
        for (state, seen) in states.iter_mut().zip(seen) {
            if !seen {
                state.push(format!("`{feature}`"));
            }
        }
    }
    let [never_off, never_on] = states;
    let mut notes = Vec::new();
    if !never_on.is_empty() {
        notes.push(format!("no required context enables {}", never_on.join(", ")));
    }
    if !never_off.is_empty() {
        notes.push(format!("each required context enables {}", never_off.join(", ")));
    }
    notes
}

/// The extern name of the link that the entry `alias` of `package` makes in `unit`. The planner names it after the
/// entry, or, for an entry with the name of its package, after the library of that package, as `md-5` names its library
/// `md5`. The extern name takes `_` for each `-`, as rustc reports it.
fn link(units: &[Unit], names: &Interner, unit: &Unit, (package, alias): (&str, &str)) -> Option<String> {
    unit.inputs.iter().find_map(|input| match *input {
        Input::Link { name, unit: library } if names.text(units[library.index()].package) != package => {
            makes(units, names, (name, library), alias).then(|| names.text(name).replace('-', "_"))
        }
        Input::Link { .. } | Input::File { .. } | Input::Run(_) | Input::Exe(_) => None,
    })
}

/// Whether the entry `alias` makes the link `name` to `library`, by the rule of [`link`].
fn makes(units: &[Unit], names: &Interner, (name, library): (Sym, Id<Unit>), alias: &str) -> bool {
    let library = &units[library.index()];
    names.text(name) == crate::plan::link_name(alias, names.text(library.package), names.text(library.krate))
}

/// Each feature of `unit` that the entry `alias` of `package` enables, when another edge still reaches the package of
/// `unit`. Removing such an entry changes the features of a reached package, so the entry is used.
fn enabled(context: &Context<'_>, unit: &Unit, (package, alias): (&str, &str)) -> Vec<String> {
    let (units, names) = (&context.units.units, context.names);
    let features: Vec<String> = (unit.features.iter())
        .filter(|(_, cause)| match *cause {
            Cause::Entry { from, dep, .. } | Cause::Domain { from, dep } => {
                names.text(from) == package && names.text(dep) == alias
            }
            Cause::Request | Cause::Feature(_) => false,
        })
        .map(|&(feature, _)| {
            format!(
                "entry `{alias}` enables feature `{}` of `{}` in context `{}`",
                names.text(feature),
                names.text(unit.package),
                context.label
            )
        })
        .collect();
    let reached = || {
        units.iter().any(|other| {
            other.inputs.iter().any(|input| match *input {
                Input::Link { name, unit: library } => {
                    units[library.index()].package == unit.package
                        && !(names.text(other.package) == package && makes(units, names, (name, library), alias))
                }
                Input::File { .. } | Input::Run(_) | Input::Exe(_) => false,
            })
        })
    };
    if features.is_empty() || !reached() {
        return Vec::new();
    }
    features
}

/// A unit in a cause: its crate, its kind, and whether it is a test harness.
pub(super) fn described(names: &Interner, unit: &Unit) -> String {
    format!(
        "crate `{}` ({}, harness {})",
        names.text(unit.krate),
        unit.kind.as_str(),
        unit.harness
    )
}

impl Entry {
    /// The entry in a note: its alias and its table, then its crate and its condition when it has them.
    fn described(&self) -> String {
        let mut text = format!("the entry is `{}` in `[{}]`", self.alias, self.class.table());
        if let Some((krate, _)) = &self.krate {
            write!(text, " of crate `{krate}`").unwrap_or_default();
        }
        if let Some(when) = &self.when {
            write!(text, ", when `{when}`").unwrap_or_default();
        }
        text
    }
}

impl Answer {
    /// Moves each unused entry whose crate a source of its package names to `named`. `places` gives the place of each
    /// entry of `unused`, in its order, below the package directory `dir`, as the query `project::Named` gives it. A
    /// `cfg` that no required context sets can hide that code from each compile, so no consumer can confirm the entry.
    /// An entry that a fuzz crate receives moves to `fuzz`, because that source can be the fuzz crate.
    pub fn named(&mut self, dir: &str, places: &[Option<String>]) {
        for (unused, place) in std::mem::take(&mut self.unused).into_iter().zip(places) {
            match place {
                Some(_) if unused.fuzzed => self.fuzz.push(unused.entry),
                Some(place) if dir.is_empty() => self.named.push((unused, place.clone())),
                Some(place) => self.named.push((unused, format!("{dir}/{place}"))),
                None => self.unused.push(unused),
            }
        }
    }

    /// Keeps each stale alias whose linked entry no source of its package names (`project::Named`), as
    /// [`Stale::linked`] tells. `places` gives the place of the crate of each stale alias with a linked entry, in
    /// order.
    pub fn kept(&mut self, places: &[Option<String>]) {
        let mut places = places.iter();
        for stale in std::mem::take(&mut self.stale) {
            match (&stale.linked, stale.linked.as_ref().and_then(|_| places.next())) {
                (Some((entry, _, reason)), Some(None)) => self.allowed.push((entry.clone(), reason.clone())),
                _ => self.stale.push(stale),
            }
        }
    }

    /// The result for people and records: `violated`, `unverified`, or `passed`. `passed` needs complete evidence,
    /// which an entry that an allowance keeps does not lower. No exit status reads it.
    #[must_use]
    pub fn result(&self) -> &'static str {
        let known = self.missing.is_empty()
            && self.doctests.is_empty()
            && self.unmet.is_empty()
            && self.attributed.is_empty()
            && self.nightly.is_empty()
            && self.outside.is_empty()
            && self.named.is_empty();
        match (self.unused.is_empty() && self.stale.is_empty(), known) {
            (false, _) => "violated",
            (true, false) => "unverified",
            (true, true) => "passed",
        }
    }
}

impl Checked {
    /// The result for people and records: `off` at the level `allow`, else that of the answer.
    #[must_use]
    pub fn result(&self) -> &'static str {
        match self.level {
            Some("allow") => "off",
            _ => self.answer.result(),
        }
    }

    /// Whether the one missing work of the package is a compile that left no result. The failure of that compile, or the
    /// context that did not run, says why, so the package adds no cause of its own.
    #[must_use]
    pub fn unbuilt(&self) -> bool {
        let missing = &self.answer.missing;
        !missing.is_empty() && missing.iter().all(|line| self.answer.unbuilt.contains(line))
    }

    /// SR4017 for each confirmed unused entry, then SR4016 for missing work, then SR4025 for the stale aliases of an
    /// allowance. Each is an error, or a warning at the `[lints]` level `warn` of the lint. A stale alias of
    /// an imported allowance is a warning. The SR4016 of doctest-only entries, of entries that a source
    /// attribute or a crate for a nightly compiler leaves unknown, of entries with an unmet condition, of entries that
    /// a source names, and of entries outside the feature policy is a warning. With `folded`, a package whose one missing
    /// work is a compile that left no result gives no SR4016 of its own: [`unbuilt`] names each such package once.
    #[must_use]
    pub fn diagnostics(&self, folded: bool) -> Vec<Diagnostic> {
        let (name, answer) = (self.package.as_str(), &self.answer);
        let raise = |code: &'static str, message: String| match self.level {
            Some("warn") => Diagnostic::warning(code, message),
            _ => Diagnostic::error(code, message),
        };
        let mut diagnostics = Vec::new();
        for Unused { entry, causes, fix, .. } in &answer.unused {
            let message = format!(
                "dependency `{}` of package `{name}` is unused in every required context",
                entry.alias
            );
            let mut diagnostic = raise("SR4017", message).note(entry.described());
            for cause in causes {
                diagnostic = diagnostic.note(cause.clone());
            }
            diagnostics.push(diagnostic.help(match fix {
                Fix::Remove => {
                    "review the declaration, then run `sr fix` to remove it, or rescope it if it has an intended use"
                        .to_owned()
                }
                Fix::MoveToTestDeps => format!(
                    "run `sr fix` to move the entry to `[test-deps]`, where the doctests of `{name}` can still use it. \
                     Remove it when no doctest uses it"
                ),
            }));
        }
        if !answer.missing.is_empty() && !(folded && self.unbuilt()) {
            let message = format!("unused dependencies of package `{name}` are unverified");
            let mut diagnostic = raise("SR4016", message);
            if !self.records {
                diagnostic = diagnostic.note(format!(
                    "toolchain `{}` keeps no record of unused externs: the record starts at 1.79",
                    self.toolchain
                ));
            }
            for missing in &answer.missing {
                diagnostic = diagnostic.note(missing.clone());
            }
            diagnostics.push(diagnostic.help("resolve the listed missing work, then repeat the required check"));
        }
        if !answer.doctests.is_empty() {
            let message = format!("the doctests of package `{name}` leave test dependencies unverified");
            let mut diagnostic = Diagnostic::warning("SR4016", message).note(format!(
                "toolchain `{}` keeps no record of the dependencies that doctests use",
                self.toolchain
            ));
            for entry in &answer.doctests {
                diagnostic = diagnostic.note(entry.described());
            }
            diagnostics.push(diagnostic.help("keep each entry while a doctest can use it, or set `doctest = false`"));
        }
        if !answer.attributed.is_empty() {
            let message = format!(
                "a source attribute of `unused_crate_dependencies` leaves dependencies of package `{name}` unverified"
            );
            let mut diagnostic = Diagnostic::warning("SR4016", message);
            for attribute in &answer.attributes {
                diagnostic = diagnostic.note(attribute.clone());
            }
            for entry in &answer.attributed {
                diagnostic = diagnostic.note(entry.described());
            }
            diagnostics.push(diagnostic.help("remove the attribute, then set the level of the lint in `[lints]`"));
        }
        if !answer.nightly.is_empty() {
            let message =
                format!("crates that need a nightly compiler leave dependencies of package `{name}` unverified");
            let mut diagnostic = Diagnostic::warning("SR4016", message);
            for consumer in &answer.unstable {
                diagnostic = diagnostic.note(consumer.clone());
            }
            for entry in &answer.nightly {
                diagnostic = diagnostic.note(entry.described());
            }
            diagnostics.push(diagnostic.help("check these crates with a nightly toolchain, or remove the attribute"));
        }
        if !answer.unmet.is_empty() {
            let message =
                format!("the required contexts of package `{name}` leave conditional dependencies unverified");
            let mut diagnostic =
                Diagnostic::warning("SR4016", message).note("no required context meets the condition of these entries");
            for entry in &answer.unmet {
                diagnostic = diagnostic.note(entry.described());
            }
            diagnostics.push(diagnostic.help(
                "check the contexts of a target that meets each condition, with `sr check --all-contexts --target \
                 <target>`. A build script and a proc macro run on the host, so their entries need a host that meets \
                 the condition",
            ));
        }
        if !answer.named.is_empty() {
            let message = format!("the sources of package `{name}` name dependencies that no required context uses");
            let mut diagnostic = Diagnostic::warning("SR4016", message);
            for (unused, place) in &answer.named {
                diagnostic =
                    (diagnostic.note(unused.entry.described())).note(format!("`{place}` names `{}`", unused.name));
            }
            diagnostics.push(diagnostic.help(
                "check the contexts that compile each named line, for example with `sr check --all-contexts --target \
                 <target>`. Remove an entry that no context uses",
            ));
        }
        if !answer.outside.is_empty() {
            let message = format!("the feature policy of package `{name}` leaves dependencies unverified");
            let mut diagnostic = Diagnostic::warning("SR4016", message);
            for note in &answer.unchecked {
                diagnostic = diagnostic.note(note.clone());
            }
            for entry in &answer.outside {
                diagnostic = diagnostic.note(entry.described());
            }
            diagnostics.push(diagnostic.help(
                "keep each entry that code under a feature uses. To check each feature on and off, set `features = \
                 \"each\"` in the `[policy]` of the package",
            ));
        }
        for imported in [false, true] {
            let stale: Vec<&Stale> = answer.stale.iter().filter(|stale| stale.imported == imported).collect();
            if stale.is_empty() {
                continue;
            }
            let message = format!(
                "the allowance of package `{name}` in `[policy.allow] unused-dependencies` keeps aliases that it does not need"
            );
            let mut diagnostic = match imported {
                true => Diagnostic::warning("SR4025", message)
                    .note("its reason starts with `imported`, as `sr import` writes it, so it fails no check"),
                false => raise("SR4025", message),
            };
            for Stale { alias, declared, .. } in stale {
                diagnostic = diagnostic.note(match (answer.absent, declared) {
                    (true, _) => format!("the project has no package `{name}`, so `{alias}` keeps no entry"),
                    (false, true) => format!("a required context uses each entry `{alias}`"),
                    (false, false) => format!("the package has no entry `{alias}` on another package"),
                });
            }
            diagnostics.push(diagnostic.help(
                "run `sr fix` to remove each named alias from `aliases`, and the entry when it keeps no other alias",
            ));
        }
        diagnostics
    }
}
