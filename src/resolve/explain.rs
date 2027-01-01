//! Conflict explanations. Gives lines of the checked derivation tree using record identities. Includes
//! fixes for user-owned causes, each proved by a solve.
//!
//! The lines follow the reporter of PubGrub (N. Weizenbaum, 2018, "Error reporting"). Each line states one
//! incompatibility of the tree, which the validator checked, so no line can give a false reason. A derived
//! incompatibility that the tree uses twice gets a number at its first line, and a later line names the number.

use std::fmt::Write as _;

use super::{
    Conflict, Filter, Index, Key, Prefer, ResolveRequest, Stop,
    encode::Fact,
    solve::{Cause, Set, Term},
    validate::{self, Package, Subject, Validator},
};
use crate::{
    format::semver::{Bucket, Version, VersionReq},
    model::{Sym, hash::FastMap},
    project::{Allowance, Scope, Source},
};

/// What a conflict says.
#[derive(Debug, Default)]
pub struct Explanation {
    /// The lines of its derivation tree, in order. The last one concludes. An empty line separates two branches.
    pub lines: Vec<String>,
    /// Each fix that a solve proves.
    pub fixes: Vec<String>,
    /// The key of the first requirement of the tree, which the report points at.
    pub key: Option<Key>,
    /// Each version that the tree rests on and that subrosa cannot state, with its content (SR6015).
    pub unsupported: Vec<String>,
}

/// A cause of a conflict that the user owns, which a fix can remove.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Owned {
    /// A requirement of a member, by its index in the request.
    Requirement(u32),
    /// A feature that a requirement of a member asks for.
    Feature(u32, Sym),
    /// Two packages of one name that the duplicate policy forbids together, with their buckets, sorted and each once.
    Duplicate(Sym, Vec<Bucket>),
    /// A package with a version that the age policy holds back.
    Age(Sym),
    /// A package with a version that the publisher filter holds back.
    Publisher(Sym),
    /// An MSRV bound of an `msrv` solution, raised to the `rust-version` that a removed version needs.
    Msrv(Version),
}

/// At most this many fixes are solved for one conflict.
const FIXES: usize = 8;

/// The conclusion of a tree.
const FAILED: &str = "the requirements have no solution";

/// Explains `conflict`, which the validator checked, with the versions of `index` at the instant `now`. Each fix solves
/// `request` with one change, against the same index.
///
/// # Errors
///
/// A [`Stop`] of the index.
pub fn explain(
    request: &ResolveRequest,
    names: &crate::model::Names,
    mut index: impl Index,
    now: i64,
    prefer: &Prefer,
    conflict: &Conflict,
) -> Result<Explanation, Stop> {
    let mut render = Render {
        validator: Validator::new(request, names, &mut index, now, prefer),
        request,
        names,
        now,
        prefer,
        conflict,
        concluded: FastMap::default(),
        lines: Vec::new(),
        owned: Vec::new(),
        toolchain: None,
        key: None,
        unsupported: Vec::new(),
    };
    let root = conflict.root;
    match conflict.incompatibilities[root as usize].cause {
        Cause::Fact(_) => {
            let fact = render.external(root)?;
            render.lines.push(format!("Because {fact}, {FAILED}."));
        }
        Cause::Derived(..) => render.build(root)?,
    }
    let Render {
        lines,
        mut owned,
        toolchain,
        key,
        unsupported,
        ..
    } = render;
    // A lower bound fixes the most with the least change, so the `msrv` raises go last, lowest first.
    owned.sort_by(|a, b| match (a, b) {
        (Owned::Msrv(a), Owned::Msrv(b)) => a.cmp(b),
        _ => matches!(a, Owned::Msrv(_)).cmp(&matches!(b, Owned::Msrv(_))),
    });
    let mut fixes = fixes(request, names, &mut index, (now, prefer), &owned)?;
    if let Some(needs) = toolchain {
        fixes.push(format!(
            "run `sr update` to take the newest build toolchain, or set `[toolchain] channel` to {needs} or newer"
        ));
    }
    Ok(Explanation {
        lines: numbered(lines),
        fixes,
        key,
        unsupported,
    })
}

/// The renderer of one tree.
struct Render<'a, I> {
    validator: Validator<'a, I>,
    request: &'a ResolveRequest,
    names: &'a crate::model::Names,
    now: i64,
    prefer: &'a Prefer,
    conflict: &'a Conflict,
    /// The line that concluded each statement, and whether a later line names it.
    concluded: FastMap<String, (usize, bool)>,
    lines: Vec<String>,
    owned: Vec<Owned>,
    /// The lowest release that a version needs, above the build toolchain.
    toolchain: Option<Version>,
    key: Option<Key>,
    unsupported: Vec<String>,
}

impl<I: Index> Render<'_, I> {
    /// The two causes of the derived incompatibility `at`, or `None` for a fact.
    fn causes(&self, at: u32) -> Option<(u32, u32)> {
        match self.conflict.incompatibilities[at as usize].cause {
            Cause::Derived(left, right) => Some((left, right)),
            Cause::Fact(_) => None,
        }
    }

    fn derived(&self, at: u32) -> bool {
        self.causes(at).is_some()
    }

    /// Pushes `line`, which concludes the derived incompatibility `at`.
    fn conclude(&mut self, at: u32, line: String) -> Result<(), Stop> {
        let said = self.said(at)?;
        self.lines.push(line);
        let last = self.lines.len() - 1;
        self.concluded.entry(said).or_insert((last, false));
        Ok(())
    }

    /// Whether a line concluded the statement of `at` already: the tree can prove one statement at two places.
    fn proved(&mut self, at: u32) -> Result<bool, Stop> {
        let said = self.said(at)?;
        Ok(self.concluded.contains_key(&said))
    }

    /// The mark of the line that concluded the statement of `at`, which the line gets at its first use. The marks
    /// become numbers in the order of the lines at the end ([`numbered`]).
    fn number(&mut self, at: u32) -> Result<String, Stop> {
        let said = self.said(at)?;
        let Some(&(line, marked)) = self.concluded.get(&said) else {
            return Ok(String::new());
        };
        if !marked {
            write!(self.lines[line], " (#{line})").unwrap_or_default();
            self.concluded.insert(said, (line, true));
        }
        Ok(format!("#{line}"))
    }

    /// Lines for derived incompatibility `at`, whose statement no line concludes yet. Gives one line per step and
    /// numbers statements that later lines reference.
    fn build(&mut self, at: u32) -> Result<(), Stop> {
        let Some((left, right)) = self.causes(at) else {
            return Ok(());
        };
        let line = match (self.derived(left), self.derived(right)) {
            (false, false) => {
                let (left, right, said) = (self.external(left)?, self.external(right)?, self.said(at)?);
                format!("Because {left} and {right}, {said}.")
            }
            (true, false) | (false, true) => {
                let (derived, external) = if self.derived(left) {
                    (left, right)
                } else {
                    (right, left)
                };
                if self.proved(derived)? {
                    let number = self.number(derived)?;
                    let (derived, fact, said) = (self.said(derived)?, self.external(external)?, self.said(at)?);
                    format!("Because {derived} ({number}) and {fact}, {said}.")
                } else {
                    // The lines of the cause come first, so each cause that the user owns is named in the order of
                    // the lines.
                    self.build(derived)?;
                    let (fact, said) = (self.external(external)?, self.said(at)?);
                    format!("And because {fact}, {said}.")
                }
            }
            (true, true) => match (self.proved(left)?, self.proved(right)?) {
                (true, true) => {
                    let (first, second) = (self.number(left)?, self.number(right)?);
                    let (left, right, said) = (self.said(left)?, self.said(right)?, self.said(at)?);
                    format!("Because {left} ({first}) and {right} ({second}), {said}.")
                }
                (true, false) => self.after(right, left, at)?,
                (false, true) => self.after(left, right, at)?,
                (false, false) => {
                    self.build(left)?;
                    if self.proved(right)? {
                        self.after_built(right, at)?
                    } else {
                        let number = self.number(left)?;
                        self.lines.push(String::new());
                        self.build(right)?;
                        let (left, said) = (self.said(left)?, self.said(at)?);
                        format!("And because {left} ({number}), {said}.")
                    }
                }
            },
        };
        self.conclude(at, line)
    }

    /// The lines of `fresh`, then the line of `at`, which follows from it and from `proved` by its number.
    fn after(&mut self, fresh: u32, proved: u32, at: u32) -> Result<String, Stop> {
        self.build(fresh)?;
        self.after_built(proved, at)
    }

    /// The line of `at`, which follows from the statement of the last line and from `proved` by its number.
    fn after_built(&mut self, proved: u32, at: u32) -> Result<String, Stop> {
        let number = self.number(proved)?;
        let (proved, said) = (self.said(proved)?, self.said(at)?);
        Ok(format!("And because {proved} ({number}), {said}."))
    }

    /// What the incompatibility `at` says: that its terms cannot all hold.
    fn said(&mut self, at: u32) -> Result<String, Stop> {
        let conflict = self.conflict;
        let mut root = false;
        let (mut held, mut needed) = (Vec::new(), Vec::new());
        for term in &conflict.incompatibilities[at as usize].terms {
            if conflict.subjects[term.var as usize] == Subject::Root {
                root |= !validate::absent(&term.set);
            } else if validate::absent(&term.set) {
                needed.push(self.term(term, true)?);
            } else {
                held.push(self.term(term, false)?);
            }
        }
        Ok(match (root, held.is_empty(), needed.is_empty()) {
            (_, true, true) => FAILED.to_owned(),
            (true, true, false) => format!("the project requires {}", needed.join(" or ")),
            (_, false, true) if held.len() == 1 => format!("{} is impossible", held[0]),
            (_, false, true) if held.len() == 2 => format!("{} cannot both hold", crate::diagnostic::and(&held)),
            (_, false, true) => format!("{} cannot all hold", crate::diagnostic::and(&held)),
            (_, false, false) if held.len() == 1 => format!("{} requires {}", held[0], needed.join(" or ")),
            (_, false, false) => format!(
                "{} together require {}",
                crate::diagnostic::and(&held),
                needed.join(" or ")
            ),
            (false, true, false) => format!("{} is required", needed.join(" or ")),
        })
    }

    /// `term`, as the versions that it holds, or for `negated` as the versions outside it.
    fn term(&mut self, term: &Term, negated: bool) -> Result<String, Stop> {
        let set = if negated {
            term.set.complement()
        } else {
            term.set.clone()
        };
        let conflict = self.conflict;
        self.subject(&conflict.subjects[term.var as usize], &set)
    }

    /// `subject` at the values of `set`.
    fn subject(&mut self, subject: &Subject, set: &Set) -> Result<String, Stop> {
        let (package, suffix) = match subject {
            Subject::Root => return Ok("the project".to_owned()),
            Subject::Package(package) => (package, String::new()),
            Subject::Feature(package, feature) => (package, format!(" with feature `{}`", self.text(*feature))),
            Subject::Default(package) => (package, " with its default features".to_owned()),
            Subject::Dep(package, name) => (package, format!(" with optional dependency `{}`", self.text(*name))),
            Subject::Choice(dependent, source, name, requirement) => {
                let who = match dependent {
                    Some(package) => format!("`{}`", self.name(package)),
                    None => "the project".to_owned(),
                };
                let buckets = self.validator.buckets(source, *name, requirement.as_ref())?;
                let chosen: Vec<String> = validate::values(set)
                    .filter_map(|at| buckets.get(at))
                    .map(|bucket| format!("{}.x", bucket))
                    .collect();
                let name = self.text(*name);
                let wanted = requirement.as_ref().map_or_else(|| "*".to_owned(), ToString::to_string);
                return Ok(format!("`{name} {wanted}` of {who} in {name} {}", chosen.join(" or ")));
            }
        };
        let versions = self.versions(package, set)?;
        Ok(format!("`{} {versions}`{suffix}", self.name(package)))
    }

    /// The versions of `package` in `set`: its bucket when it holds each kept one, else each run of them.
    fn versions(&mut self, package: &Package, set: &Set) -> Result<String, Stop> {
        let (candidates, kept) = self.validator.versions(package)?;
        let values: Vec<usize> = validate::values(set).filter(|&at| at < kept.len()).collect();
        if values.len() == kept.len() && !kept.is_empty() {
            return Ok(match package.2 {
                Bucket::Patch(..) => candidates[kept[0]].version.to_string(),
                bucket => format!("{bucket}.x"),
            });
        }
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for at in values {
            match runs.last_mut() {
                Some((_, end)) if *end + 1 == at => *end = at,
                _ => runs.push((at, at)),
            }
        }
        let version = |at: usize| &candidates[kept[at]].version;
        let runs: Vec<String> = (runs.into_iter())
            .map(|(start, end)| match end - start {
                0 => version(start).to_string(),
                more => format!("{}–{} ({} versions)", version(start), version(end), more + 1),
            })
            .collect();
        Ok(runs.join(", "))
    }

    /// The name of `package`, then the text of its source, as in the identity of a record.
    fn name(&self, (source, name, _): &Package) -> String {
        format!("{}{}", self.text(*name), super::lock::source_suffix(source))
    }

    fn text(&self, sym: Sym) -> String {
        self.names.read().text(sym).to_owned()
    }

    fn permitted_parents(&self, parent: Sym, name: Sym) -> Option<String> {
        let rules: Vec<_> = self
            .request
            .policy
            .edge_bans(parent, name, self.now)
            .map(|ban| {
                let parents = ban.via.iter().map(|&p| self.text(p)).collect::<Vec<_>>().join(", ");
                let range = ban.version.as_ref().map_or_else(String::new, |v| format!(" {v}"));
                format!(
                    "the supply-chain policy permits `{}{range}` only through `{parents}` ({})",
                    self.text(name),
                    ban.reason
                )
            })
            .collect();
        (!rules.is_empty()).then(|| rules.join(". "))
    }

    /// The sentence of the fact of incompatibility `at`.
    fn external(&mut self, at: u32) -> Result<String, Stop> {
        let conflict = self.conflict;
        let incompatibility = &conflict.incompatibilities[at as usize];
        let Cause::Fact(fact) = incompatibility.cause else {
            return self.said(at);
        };
        let terms = &incompatibility.terms;
        Ok(match &self.conflict.facts[fact as usize] {
            Fact::Root => "the project resolves".to_owned(),
            Fact::Cycle(_) => "these versions and bindings form an active build cycle".to_owned(),
            Fact::Requirement(index) => {
                let requirement = &self.request.requirements[*index as usize];
                self.owned(Owned::Requirement(*index));
                self.key.get_or_insert_with(|| requirement.id.clone());
                let Some((source, name, wanted, ..)) = validate::want(&requirement.dep) else {
                    return Ok("a requirement on a member".to_owned());
                };
                let text = format!("`{} {}`", self.text(name), shown(wanted));
                match terms.last().filter(|_| terms.len() > 1) {
                    None => match self.permitted_parents(self.request.roots[requirement.member as usize].name, name) {
                        Some(policy) => policy,
                        None => self.unmatched(source, name, wanted)?,
                    },
                    Some(target) => {
                        if let Subject::Feature(_, feature) = &conflict.subjects[target.var as usize] {
                            self.owned(Owned::Feature(*index, *feature));
                        }
                        let suffix = self.suffix(target);
                        let Key { manifest, path } = &requirement.id;
                        format!("`{manifest}` requires {text}{suffix} at `{path}`")
                    }
                }
            }
            Fact::Edge(version, edge) => {
                let first = &terms[0];
                let dependent = self.term(first, false)?;
                let Some(package) = package(&conflict.subjects[first.var as usize]) else {
                    return Ok(dependent);
                };
                let (candidates, kept) = self.validator.versions(package)?;
                let found = kept.iter().find(|&&at| candidates[at].version == *version);
                let Some(dep) = found.and_then(|&at| candidates[at].deps.get(*edge as usize)).cloned() else {
                    return Ok(dependent);
                };
                let Some((source, name, wanted, ..)) = validate::want(&dep) else {
                    return Ok(dependent);
                };
                match terms.len() {
                    1 => {
                        let unmatched = match self.permitted_parents(package.1, name) {
                            Some(policy) => policy,
                            None => self.unmatched(source, name, wanted)?,
                        };
                        format!(
                            "{dependent} depends on `{} {}`, and {unmatched}",
                            self.text(name),
                            shown(wanted)
                        )
                    }
                    _ => {
                        let suffix = self.suffix(&terms[terms.len() - 1]);
                        format!("{dependent} depends on `{} {}`{suffix}", self.text(name), shown(wanted))
                    }
                }
            }
            Fact::Tie => {
                let (feature, package) = (self.term(&terms[0], false)?, self.term(&terms[1], true)?);
                format!("{feature} needs {package}")
            }
            Fact::Entry(entry) => {
                let first = &terms[0];
                let feature = self.term(first, false)?;
                let text = match &conflict.subjects[first.var as usize] {
                    Subject::Feature(package, name) => self.entry(package, *name, *entry, &first.set)?,
                    _ => None,
                };
                match text {
                    Some(text) => format!("{feature} enables `{text}`"),
                    None => feature,
                }
            }
            Fact::Default => format!("{} enables feature `default`", self.term(&terms[0], false)?),
            Fact::FeaturePolicy => format!(
                "the project supply-chain policy forbids {}",
                self.term(&terms[0], false)?
            ),
            Fact::Missing => {
                let first = &terms[0];
                match &conflict.subjects[first.var as usize] {
                    Subject::Feature(package, feature) => {
                        let (versions, declared) = (
                            self.versions(package, &first.set)?,
                            self.declared(package, &first.set, *feature)?,
                        );
                        let (package, feature) = (self.name(package), self.text(*feature));
                        format!("`{package} {versions}` has no feature `{feature}`{declared}")
                    }
                    Subject::Dep(package, name) => {
                        let versions = self.versions(package, &first.set)?;
                        let (package, name) = (self.name(package), self.text(*name));
                        format!("`{package} {versions}` has no optional dependency `{name}`")
                    }
                    _ => self.term(first, false)?,
                }
            }
            Fact::Links(links) => {
                let links = self.text(*links);
                match &terms[..] {
                    [one] => {
                        let one = self.term(one, false)?;
                        format!("{one} links `{links}`, and a member links it too")
                    }
                    [left, right, ..] => {
                        let (left, right) = (self.term(left, false)?, self.term(right, false)?);
                        format!("{left} and {right} both link `{links}`")
                    }
                    [] => format!("two packages link `{links}`"),
                }
            }
            Fact::Newest(_) => {
                let dependent = self.term(&terms[0], false)?;
                format!(
                    "{dependent} has two entries on one package, and an entry binds the newest version that the other \
                     binds and that it matches"
                )
            }
            Fact::Together(first, second) => {
                let request = self.request;
                let (a, b) = (
                    &request.requirements[*first as usize],
                    &request.requirements[*second as usize],
                );
                self.owned(Owned::Requirement(*first));
                self.owned(Owned::Requirement(*second));
                self.key.get_or_insert_with(|| a.id.clone());
                let entry = |requirement: &super::Requirement| {
                    let Some((_, name, wanted, ..)) = validate::want(&requirement.dep) else {
                        return String::new();
                    };
                    let wanted = format!("`{} {}`", self.text(name), shown(wanted));
                    match requirement.dep.spec().condition() {
                        Some(when) => format!("{wanted} where `{when}` at `{}`", requirement.entry),
                        None => format!("{wanted} at `{}`", requirement.entry),
                    }
                };
                let on = match (&a.targets, &b.targets) {
                    (Some(x), Some(y)) => (x.iter().find(|target| y.contains(target)))
                        .map_or_else(String::new, |&target| {
                            format!(" on `{}`", request.targets[target as usize])
                        }),
                    _ => String::new(),
                };
                format!(
                    "`{}` requires {} and {}, and one crate links both as `{}`{on}",
                    a.id.manifest,
                    entry(a),
                    entry(b),
                    self.text(a.dep.name)
                )
            }
            Fact::Duplicate(name) => {
                let buckets: Vec<Bucket> = (terms.iter())
                    .filter_map(|term| package(&conflict.subjects[term.var as usize]).map(|package| package.2))
                    .collect();
                if let [left, right] = buckets[..] {
                    // Two sources of one name can share a bucket, and an entry lists each bucket once.
                    let mut buckets = vec![left.min(right), left.max(right)];
                    buckets.dedup();
                    self.owned(Owned::Duplicate(*name, buckets));
                }
                let (left, right) = (self.term(&terms[0], false)?, self.term(&terms[1], false)?);
                let policy = self.request.policy.duplicates;
                format!("`[policy] duplicates = \"{policy}\"` forbids {left} and {right} together")
            }
        })
    }

    /// The features or `default` that `target`, the last term of a requirement or an edge, asks for.
    fn suffix(&self, target: &Term) -> String {
        match &self.conflict.subjects[target.var as usize] {
            Subject::Feature(_, feature) => format!(" with feature `{}`", self.text(*feature)),
            Subject::Default(_) => " with its default features".to_owned(),
            _ => String::new(),
        }
    }

    /// The text of entry `entry` of `feature` at the first version of `set` of `package`.
    fn entry(&mut self, package: &Package, feature: Sym, entry: u32, set: &Set) -> Result<Option<String>, Stop> {
        let (candidates, kept) = self.validator.versions(package)?;
        let first = validate::values(set).find_map(|at| kept.get(at).copied());
        let declared = first.and_then(|at| candidates[at].features.iter().find(|declared| declared.name == feature));
        let text = declared
            .and_then(|declared| declared.enables.get(entry as usize))
            .copied();
        // An entry is its text: `f`, `dep:x`, `x/f`, or `x?`.
        Ok(text.map(|text| self.text(text)))
    }

    /// The features that the newest version of `set` of `package` declares, as " (it declares `a`, `b`)", or the one
    /// nearest `wanted`.
    fn declared(&mut self, package: &Package, set: &Set, wanted: Sym) -> Result<String, Stop> {
        let (candidates, kept) = self.validator.versions(package)?;
        let newest = validate::values(set).filter_map(|at| kept.get(at).copied()).last();
        let mut features: Vec<String> = newest
            .map(|at| {
                candidates[at]
                    .features
                    .iter()
                    .map(|feature| self.text(feature.name))
                    .collect()
            })
            .unwrap_or_default();
        features.sort();
        if let Some(near) = crate::diagnostic::closest(&self.text(wanted), features.iter().map(String::as_str)) {
            return Ok(format!(" (the nearest is `{near}`)"));
        }
        Ok(match features.len() {
            0 => " (it declares none)".to_owned(),
            count => {
                let shown: Vec<String> = features.iter().take(12).map(|feature| format!("`{feature}`")).collect();
                let more = count.saturating_sub(12);
                let rest = if more > 0 {
                    format!(", and {more} more")
                } else {
                    String::new()
                };
                format!(" (it declares {}{rest})", shown.join(", "))
            }
        })
    }

    /// Why no retained version of `name` from `source` matches `wanted`. Lists removed matching versions, newest
    /// first, with filter reasons. Otherwise, gives the index's newest version.
    fn unmatched(&mut self, source: &Source, name: Sym, wanted: Option<&VersionReq>) -> Result<String, Stop> {
        let source = self.validator.target((source, name, wanted))?;
        let file = self.validator.file(&source, name)?;
        let candidates = std::sync::Arc::clone(&file.candidates);
        let mut removed: Vec<(usize, Filter)> = (file.excluded.iter())
            .filter(|excluded| wanted.is_none_or(|wanted| wanted.matches(&candidates[excluded.index].version)))
            .map(|excluded| (excluded.index, excluded.filter))
            .collect();
        removed.sort_by(|a, b| candidates[b.0].version.cmp(&candidates[a.0].version));
        let text = format!("no version of `{}` matches `{}`", self.text(name), shown(wanted));
        if removed.is_empty() {
            return Ok(match nearest(&candidates, wanted) {
                Some(nearest) => format!("{text} (the newest near it is `{nearest}`)"),
                None => format!("{text} (the index has no version of it)"),
            });
        }
        // Removed versions next to each other with one reason are one group, newest first.
        let mut groups: Vec<(String, Vec<&Version>)> = Vec::new();
        for &(index, filter) in &removed {
            let candidate = &candidates[index];
            let reason = self.reason(candidate, filter);
            match groups.last_mut() {
                Some((last, versions)) if *last == reason => versions.push(&candidate.version),
                _ => groups.push((reason, vec![&candidate.version])),
            }
        }
        let mut reasons: Vec<String> = (groups.iter().take(3))
            .map(|(reason, versions)| match &versions[..] {
                [one] => format!("`{one}` {reason}"),
                [newest, .., oldest] => format!("`{oldest}`–`{newest}` ({} versions), each {reason}", versions.len()),
                [] => String::new(),
            })
            .collect();
        let more: usize = groups.iter().skip(3).map(|(_, versions)| versions.len()).sum();
        if more > 0 {
            reasons.push(format!("and {more} more"));
        }
        Ok(format!("{text} ({})", reasons.join("; ")))
    }

    /// Why `filter` removed `candidate`, and the cause that the user owns.
    fn reason(&mut self, candidate: &super::Candidate, filter: Filter) -> String {
        let needs = candidate.rust_version.as_ref();
        match (filter, needs) {
            (Filter::Unsupported, _) => {
                let content = candidate.unsupported.as_deref().unwrap_or_default();
                let version = format!("`{} {}`: {content}", self.text(candidate.name), candidate.version);
                self.unsupported.push(version);
            }
            (Filter::Msrv, Some(needs)) => self.owned(Owned::Msrv(needs.clone())),
            (Filter::Toolchain, Some(needs)) if self.toolchain.as_ref().is_none_or(|lowest| needs < lowest) => {
                self.toolchain = Some(needs.clone());
            }
            (Filter::PublishAge, _) => self.owned(Owned::Age(candidate.name)),
            (Filter::Publisher, _) => self.owned(Owned::Publisher(candidate.name)),
            (Filter::Precise, _) => {
                if let Some(pin) = self.prefer.pinned(&candidate.source, candidate.name) {
                    return format!("is not the pinned `{pin}`");
                }
            }
            _ => {}
        }
        removed(&self.request.policy, self.now, candidate, filter)
    }

    fn owned(&mut self, owned: Owned) {
        if !self.owned.contains(&owned) {
            self.owned.push(owned);
        }
    }
}

/// Why `filter` of `policy` removed `candidate` at the instant `now`, as a predicate of the version.
pub(super) fn removed(policy: &super::Policy, now: i64, candidate: &super::Candidate, filter: Filter) -> String {
    let needs = shown_version(candidate.rust_version.as_ref());
    match filter {
        Filter::Unsupported => {
            let content = candidate.unsupported.as_deref().unwrap_or_default();
            format!("holds what subrosa cannot read ({content})")
        }
        Filter::Denied(index) => format!(
            "is denied by the project supply-chain policy ({})",
            policy.denied[index].reason
        ),
        Filter::Patch => "is not the version of the `[patch]` of its name".to_owned(),
        Filter::Yanked => "is yanked".to_owned(),
        Filter::Precise => "is not the pinned version".to_owned(),
        Filter::Advisory => "is not a newer release that fixes the advisory".to_owned(),
        Filter::Msrv => {
            let bound = (policy.msrv.as_ref())
                .map(|(bound, _)| bound.to_string())
                .unwrap_or_default();
            format!("needs rustc {needs}, above `rust-version` {bound}")
        }
        Filter::Toolchain => {
            let release = policy.toolchain.as_ref().map(ToString::to_string).unwrap_or_default();
            format!("needs rustc {needs}, above the build toolchain {release}")
        }
        Filter::Log => "is not in the checksum log of its registry".to_owned(),
        Filter::Publisher => match &candidate.log {
            super::Logged::Entry(entry) => format!("is {}", entry.weaker.as_deref().unwrap_or_default()),
            super::Logged::Unchecked | super::Logged::Absent | super::Logged::Staged => String::new(),
        },
        Filter::PublishAge => {
            let age = span(i64::try_from(policy.min_publish_age).unwrap_or(i64::MAX));
            match candidate.published {
                Some(published) => format!(
                    "was published {} ago, and the minimum age is {age}",
                    span(now.saturating_sub(published))
                ),
                None => format!("has no publish time, and the minimum age is {age}"),
            }
        }
    }
}

/// The version of `candidates` nearest `wanted`: the newest release in the bucket of its first comparator, else the
/// newest release, else the newest version.
fn nearest<'c>(candidates: &'c [super::Candidate], wanted: Option<&VersionReq>) -> Option<&'c Version> {
    let first = wanted.and_then(|wanted| wanted.comparators().first());
    let bucket = first.map(|first| {
        Version::new(first.major(), first.minor().unwrap_or(0), first.patch().unwrap_or(0)).compat_bucket()
    });
    let versions = || candidates.iter().map(|candidate| &candidate.version);
    let releases = || versions().filter(|version| version.pre.is_empty());
    (releases()
        .filter(|version| Some(version.compat_bucket()) == bucket)
        .max())
    .or_else(|| releases().max())
    .or_else(|| versions().max())
}

/// `lines` with each mark `#<line>` as a number, in the order of the lines that the marks name.
fn numbered(mut lines: Vec<String>) -> Vec<String> {
    let marked: Vec<usize> = (0..lines.len())
        .filter(|&line| lines[line].ends_with(&format!("(#{line})")))
        .collect();
    for (number, line) in marked.iter().enumerate() {
        let (mark, number) = (format!("(#{line})"), format!("({})", number + 1));
        for text in &mut lines {
            *text = text.replace(&mark, &number);
        }
    }
    lines
}

fn package(subject: &Subject) -> Option<&Package> {
    match subject {
        Subject::Package(package)
        | Subject::Feature(package, _)
        | Subject::Default(package)
        | Subject::Dep(package, _) => Some(package),
        Subject::Root | Subject::Choice(..) => None,
    }
}

/// A requirement as written, or `*` for any version.
fn shown(wanted: Option<&VersionReq>) -> String {
    wanted.map_or_else(|| "*".to_owned(), ToString::to_string)
}

/// A `rust-version`, or `?` when a candidate states none.
fn shown_version(version: Option<&Version>) -> String {
    version.map_or_else(|| "?".to_owned(), ToString::to_string)
}

/// A span of seconds in its largest whole unit: weeks, days, hours, or minutes.
fn span(seconds: i64) -> String {
    let unit = [(604_800, "week"), (86_400, "day"), (3_600, "hour"), (60, "minute")]
        .into_iter()
        .find(|(size, _)| seconds >= *size);
    let (count, unit) = unit.map_or_else(|| (seconds.max(0), "second"), |(size, unit)| (seconds / size, unit));
    match count {
        1 => format!("1 {unit}"),
        _ => format!("{count} {unit}s"),
    }
}

/// Each fix of `owned` that a solve of `request` with one change proves, at most [`FIXES`] of them.
fn fixes(
    request: &ResolveRequest,
    names: &crate::model::Names,
    index: &mut impl Index,
    (now, prefer): (i64, &Prefer),
    owned: &[Owned],
) -> Result<Vec<String>, Stop> {
    let mut fixes = Vec::new();
    let mut raised = false;
    for owned in owned.iter().take(FIXES) {
        // One raise of the bound is the fix: the lowest that solves.
        if raised && matches!(owned, Owned::Msrv(_)) {
            continue;
        }
        // The first change of the fix that solves proves it.
        for changed in changed(request, names, owned) {
            match super::resolve(&changed, names, &mut *index, now, prefer) {
                Ok(super::Resolution {
                    outcome: Ok(solution), ..
                }) => {
                    raised |= matches!(owned, Owned::Msrv(_));
                    fixes.push(fix(request, names, owned, &solution));
                    break;
                }
                Ok(_) | Err(Stop::Failed(_)) => {}
                Err(Stop::Interrupted) => return Err(Stop::Interrupted),
            }
        }
    }
    Ok(fixes)
}

/// Each change of `request` that can fix `owned`, in order: none for a fix that no solve proves. A requirement takes
/// the releases of its bucket, then any release.
fn changed(request: &ResolveRequest, names: &crate::model::Names, owned: &Owned) -> Vec<ResolveRequest> {
    let mut changed = request.clone();
    let allow = |rule, name: Sym, buckets| Allowance {
        rule,
        scope: Scope::Package(names.read().text(name).to_owned()),
        buckets,
        aliases: Vec::new(),
        reason: String::new(),
        expires: None,
    };
    match owned {
        Owned::Requirement(index) => {
            let crate::project::Target::External(written) = &request.requirements[*index as usize].dep.target else {
                return Vec::new();
            };
            let first = written.version.as_ref().and_then(|wanted| wanted.comparators().first());
            let bucket = first.map(|first| {
                Version::new(first.major(), first.minor().unwrap_or(0), first.patch().unwrap_or(0)).compat_bucket()
            });
            let wider = bucket
                .map(|bucket| format!("^{bucket}"))
                .into_iter()
                .chain(["*".to_owned()]);
            return (wider.filter_map(|text| VersionReq::parse(&text).ok()))
                .map(|wanted| {
                    let mut changed = request.clone();
                    if let crate::project::Target::External(written) =
                        &mut changed.requirements[*index as usize].dep.target
                    {
                        written.version = Some(wanted);
                    }
                    changed
                })
                .collect();
        }
        Owned::Feature(index, feature) => {
            let dep = &mut changed.requirements[*index as usize].dep;
            let mut spec = dep.spec().clone();
            spec.features.retain(|held| held != feature);
            dep.spec = Some(Box::new(spec));
        }
        Owned::Duplicate(name, buckets) => changed.policy.allow.push(allow("duplicates", *name, buckets.clone())),
        Owned::Age(name) => changed.policy.allow.push(allow("publish-age", *name, Vec::new())),
        Owned::Publisher(name) => changed.policy.allow.push(allow("publisher", *name, Vec::new())),
        Owned::Msrv(needs) => match changed.policy.msrv.as_mut() {
            Some((bound, _)) => *bound = needs.clone(),
            None => return Vec::new(),
        },
    }
    vec![changed]
}

/// The text of the fix of `owned`, which `solution` proves.
fn fix(request: &ResolveRequest, names: &crate::model::Names, owned: &Owned, solution: &super::Solution) -> String {
    let text = |sym: Sym| names.read().text(sym).to_owned();
    match owned {
        Owned::Requirement(index) => {
            let requirement = &request.requirements[*index as usize];
            let (name, version) = match solution.requirements()[*index as usize] {
                Some(record) => {
                    let candidate = solution.records()[record as usize].candidate();
                    (candidate.name, &candidate.version)
                }
                None => {
                    let (source, name, ..) = validate::want(&requirement.dep).expect("a requirement names a package");
                    let member = request
                        .bound_member(&names.read(), (source, name, None))
                        .expect("the checked requirement binds a member");
                    let version = member.version.as_ref().expect("a widened requirement needs a version");
                    (member.name, version)
                }
            };
            let exact = validate::want(&requirement.dep)
                .and_then(|(_, _, wanted, ..)| wanted)
                .is_some_and(VersionReq::is_exact);
            let wanted = if exact {
                format!("={version}")
            } else {
                version.to_string()
            };
            let Key { manifest, path } = &requirement.id;
            let name = text(name);
            format!("require `{name} {wanted}` at `{path}` in `{manifest}`")
        }
        Owned::Feature(index, feature) => {
            let Key { manifest, path } = &request.requirements[*index as usize].id;
            format!("remove feature `{}` from `{path}` in `{manifest}`", text(*feature))
        }
        Owned::Duplicate(name, buckets) => super::policy::allowance(&text(*name), buckets),
        Owned::Age(name) => {
            let name = text(*name);
            format!(
                "exempt `{name}` from the minimum age with `{{ package = \"{name}\", reason = \"…\" }}` in \
                 `[policy.allow] publish-age`"
            )
        }
        Owned::Publisher(name) => {
            let name = text(*name);
            format!(
                "exempt `{name}` from the publisher check with `{{ package = \"{name}\", reason = \"…\" }}` in \
                 `[policy.allow] publisher`"
            )
        }
        Owned::Msrv(needs) => {
            let member = request.policy.msrv.as_ref().map_or(0, |(_, member)| *member);
            format!(
                "raise `rust-version` of `{}` to {needs}",
                text(request.roots[member as usize].name)
            )
        }
    }
}
