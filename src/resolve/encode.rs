//! The Rust encoding: the variables and facts of one request, which the solver reads.
//!
//! A package variable is one compatibility bucket of one package. Its candidates are the versions of the bucket that
//! the filters keep, oldest first. A feature, `default`, or optional-dependency variable has the candidates of its
//! package, and a decision of one requires the package at the same version. A choice variable picks the bucket of an
//! edge whose requirement matches more than one. Features use native semantics. `dep:x` enables
//! optional dependency `x`. `x/f` requests feature `f` of `x` wherever `x` is enabled. `x?` enables package feature
//! `x` wherever dependency `x` is enabled.
//!
//! Each index file's record (`versions.rs`) holds its versions' edge groups and the versions matching each
//! requirement. Builds these once per file. The encoding maps them onto the versions that the filters keep. Package
//! variable edges group by requirement. One fact covers every version with that edge. A conflict on that fact removes
//! all those versions at once.

use std::{collections::BTreeMap, num::NonZeroU32, sync::Arc};

use super::{
    Candidate, Prefer, ResolveRequest, Stop, narrow,
    solve::{self, Cause, Incompatibility, Problem, Rank, Set, Term},
    validate::{self, Subject},
    versions::{Versions, Want, Written},
};
use crate::{
    diagnostic::Diagnostic,
    engine::exceeded,
    format::semver::{Bucket, Version, VersionReq},
    model::{
        BitSet, Id, Names, Sym,
        hash::{FastMap, FastSet},
    },
    project::{Dep, DepClass, Entry, Patch, Source},
};

/// The versions of each package. The metadata bridge waits for a miss only.
pub trait Index {
    /// The record of the versions of `name` from `source`, as one index file lists them.
    ///
    /// # Errors
    ///
    /// The diagnostic of metadata that is not available. A resolve fails with it, never with an incompatibility.
    fn versions(&mut self, source: &Source, name: Sym) -> Result<Arc<Versions>, Diagnostic>;

    /// Names a package that the resolve reads soon, with the edge `written` that names it, so its record can arrive
    /// first. It changes no result. An index that holds each record ignores it.
    fn want(&mut self, _written: Written<'_>) {}
}

impl<I: Index> Index for &mut I {
    fn versions(&mut self, source: &Source, name: Sym) -> Result<Arc<Versions>, Diagnostic> {
        (**self).versions(source, name)
    }

    fn want(&mut self, written: Written<'_>) {
        (**self).want(written);
    }
}

/// Why an incompatibility of the encoding holds: the external facts of a derivation tree, which the validator checks
/// against the rules that they name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Fact {
    /// The root is present.
    Root,
    /// A requirement of a member, by its index in the request. With no term but the root, no version matches it.
    Requirement(u32),
    /// An edge of a version, by the version and the index of the edge in it. The first term names its package, or the
    /// optional dependency of the edge. Each version of a term of the package has an equal edge.
    Edge(Version, u32),
    /// A feature, `default`, or dependency variable takes the version of its package.
    Tie,
    /// An entry of a feature, by its index. The first term names the feature and its version.
    Entry(u32),
    /// The `default` feature of a version.
    Default,
    /// No version of the first term has a feature or an optional dependency of its name.
    Missing,
    /// The project policy forbids an enabled dependency feature.
    FeaturePolicy,
    /// Two packages with one `links` value, or a package with the `links` value of a member.
    Links(Sym),
    /// Two buckets of one package that the duplicate policy forbids.
    Duplicate(Sym),
    /// Two edges of one dependent on one package (rule 9): the fact of the edge that takes a bucket, then the fact of
    /// the edge that binds a newer one.
    Newest(Box<[Fact; 2]>),
    /// Two requirements of one member that apply together (rule 10), by their indices in the request.
    Together(u32, u32),
    /// The active cycle at this position in the constraints of the plan.
    Cycle(u32),
}

/// The versions of one package from one source.
struct Package {
    source: Source,
    name: Sym,
    versions: Arc<Versions>,
    candidates: Arc<[Candidate]>,
    /// Candidate buckets retained by filters, oldest first. Each bucket has a run in [`Encoding::lists`] containing
    /// its candidates' record indices.
    buckets: Vec<(Bucket, Run)>,
}

/// A run of a list of the encoding: its start and its end.
type Run = (u32, u32);

/// What a variable stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Root,
    /// A bucket of a package, by its index.
    Package(u32, Bucket),
    /// A feature of a package variable.
    Feature(u32, Sym),
    /// The `default` feature of a package variable.
    Default(u32),
    /// An optional dependency of a package variable.
    Dep(u32, Sym),
    /// The bucket of an edge whose requirement matches more than one: its dependent variable, package, and
    /// requirement.
    Choice(u32, u32, Option<VersionReq>),
}

struct Var {
    key: Key,
    /// For a package variable, each candidate, by index into its package. For a choice, the package variable of each
    /// bucket. A run of [`Encoding::lists`], empty for a variable that takes the candidates of its package variable.
    candidates: Run,
    /// One-based index in `Encoding::groups` for a variable with edges.
    groups: Option<NonZeroU32>,
    /// Whether a root requirement names it.
    direct: bool,
}

/// Shared edges of a package variable's candidates. Each has a want index, candidate set, first matching candidate and
/// edge, and a flag for existing facts.
type Group = (u32, Set, (u32, u32), bool);

/// A package variable's edge groups and each candidate's groups, in group order. One list holds candidate `c`'s
/// groups at `of[starts[c]..starts[c + 1]]`.
#[derive(Default)]
struct Groups {
    all: Vec<Group>,
    of: Vec<u32>,
    starts: Vec<u32>,
}

/// An edge that stated its facts: the term that turns it on, the buckets that it matches, its choice, and its cause.
type Sibling = (Term, Run, Option<u32>, Cause);

/// Walk at least one edge. Each variable enters the stack at most once, also on a cyclic graph.
fn reaches<I: Iterator<Item = u32>>(count: usize, start: u32, end: u32, edges: impl Fn(u32) -> I) -> bool {
    let mut pending = Vec::new();
    let mut seen = None;
    let mut from = start;
    loop {
        for to in edges(from) {
            if to == end {
                return true;
            }
            let seen = seen.get_or_insert_with(|| BitSet::<Var>::new(count));
            if seen.insert(Id::from_index(to as usize).expect("a variable fits in u32")) {
                pending.push(to);
            }
        }
        let Some(next) = pending.pop() else { return false };
        from = next;
    }
}

/// One conditional feature request, with the terms and want that own its facts.
struct Conditional {
    when: Vec<Term>,
    from: u32,
    want: Want,
    cause: Cause,
}

/// Conditional requests before or after their dependency facts expand at one version.
enum ConditionalState {
    Waiting(Vec<Conditional>),
    Expanded,
}

/// The encoding of one request.
pub(super) struct Encoding<'a, I> {
    request: &'a ResolveRequest,
    names: &'a Names,
    index: I,
    now: i64,
    prefer: &'a Prefer,
    packages: Vec<Package>,
    /// Each package by name, with its source: a lookup copies no source.
    by_name: FastMap<Sym, Vec<(Source, u32)>>,
    vars: Vec<Var>,
    lookup: FastMap<Key, u32>,
    /// The lists of candidates and of buckets, in runs.
    lists: Vec<u32>,
    /// The buckets that each requirement of a package matches, as a run of [`Encoding::sets`]. The key combines the
    /// package and requirement set in its record. The record retains the set while the encoding holds it. Its address
    /// identifies the requirement.
    matched: FastMap<(u32, usize), Run>,
    /// The package variable of each bucket that a requirement matches, with the set of the versions that it matches.
    sets: Vec<(u32, Set)>,
    /// The group of the variable of each group of a record, while [`Encoding::group`] runs.
    local: Vec<Option<NonZeroU32>>,
    /// Only package and dependency variables with edges need a group table.
    groups: Vec<Groups>,
    /// Each optional dependency's expansion state at one candidate. Facts stay expanded across backtracking.
    conditional: FastMap<(u32, u32), ConditionalState>,
    /// The package variables of each name, when the policy can forbid duplicates.
    named: Option<FastMap<Sym, Vec<u32>>>,
    /// The package variables with a candidate of each `links` value.
    linked: FastMap<Sym, Vec<u32>>,
    /// The preferred candidates of each package variable that has one.
    preferred: FastMap<u32, Set>,
    /// Each package variable that takes its lowest version ([`Prefer::lowest`]).
    lowest: FastSet<u32>,
    /// Decision order for named updates and their requested bucket choices. During a plan
    /// repair, decide packages that can break the observed cycle before other lock preferences.
    first: FastMap<u32, u32>,
    /// The rules of each new package variable with the others, which the next facts give.
    rules: Vec<Incompatibility>,
    /// The edges of each dependent on each package, by the dependent variable, its member for the root, and the package.
    siblings: BTreeMap<(u32, u32, u32), Vec<Sibling>>,
    /// The fact of each cause, by its index.
    pub(super) facts: Vec<Fact>,
    /// Each cycle waits for its last package or bucket choice. No cycle starts an index read.
    cycles: Vec<bool>,
    /// The warnings of the filters.
    pub(super) warnings: Vec<Diagnostic>,
}

/// Whether `dep` is the optional edge `name` of its version: not of the dev table.
fn optional(dep: &Dep, name: Sym) -> bool {
    dep.name == name && dep.class != DepClass::Test && dep.spec().optional
}

impl<'a, I: Index> Encoding<'a, I> {
    pub(super) fn new(request: &'a ResolveRequest, names: &'a Names, index: I, now: i64, prefer: &'a Prefer) -> Self {
        let mut encoding = Self {
            request,
            names,
            index,
            now,
            prefer,
            packages: Vec::new(),
            by_name: FastMap::default(),
            vars: Vec::new(),
            lookup: FastMap::default(),
            lists: Vec::new(),
            matched: FastMap::default(),
            sets: Vec::new(),
            local: Vec::new(),
            groups: Vec::new(),
            conditional: FastMap::default(),
            named: request.denies_duplicates(None).then(FastMap::default),
            linked: FastMap::default(),
            preferred: FastMap::default(),
            lowest: FastSet::default(),
            first: FastMap::default(),
            rules: Vec::new(),
            siblings: BTreeMap::new(),
            facts: Vec::new(),
            cycles: vec![false; prefer.cycles.len()],
            warnings: Vec::new(),
        };
        encoding.var(Key::Root, (0, 0));
        encoding.fact(Fact::Root);
        encoding
    }

    /// The number of index files that the encoding read.
    pub(super) fn requests(&self) -> u32 {
        narrow(self.packages.len())
    }

    fn fact(&mut self, fact: Fact) -> Cause {
        self.facts.push(fact);
        Cause::Fact(narrow(self.facts.len() - 1))
    }

    /// The variable of `key`, made with `candidates` when it is new. A new package variable states its rules with
    /// each other one.
    fn var(&mut self, key: Key, candidates: Run) -> u32 {
        if let Some(&var) = self.lookup.get(&key) {
            return var;
        }
        let var = narrow(self.vars.len());
        self.lookup.insert(key.clone(), var);
        self.vars.push(Var {
            key,
            candidates,
            groups: None,
            direct: false,
        });
        match self.vars[var as usize].key {
            Key::Package(package, bucket) => {
                self.rules(var, package, bucket);
                self.prefer(var, package);
            }
            Key::Choice(_, package, _) if self.prefer.chooses_first() => {
                if let Some(place) = self.prefer.place(self.packages[package as usize].name) {
                    self.first.insert(var, place);
                }
            }
            _ => {}
        }
        if !self.cycles.is_empty() && matches!(self.vars[var as usize].key, Key::Package(..) | Key::Choice(..)) {
            for at in 0..self.cycles.len() {
                if !self.cycles[at]
                    && let Some(terms) = self.cycle(&self.prefer.cycles[at])
                {
                    self.cycles[at] = true;
                    let cause = self.fact(Fact::Cycle(narrow(at)));
                    self.rules.push(Incompatibility { terms, cause });
                }
            }
        }
        var
    }

    /// Wait until all variables of the failed selection exist. A binding with only one matching
    /// bucket needs no choice term. Its package term already fixes the version.
    fn cycle(&self, cycle: &super::Cycle) -> Option<Vec<Term>> {
        let variable = |(source, name, bucket): &validate::Package| {
            let package = self.known(source, *name)?;
            self.lookup.get(&Key::Package(package, *bucket)).copied()
        };
        let mut terms = Vec::with_capacity(cycle.versions.len());
        for (package, version) in &cycle.versions {
            let var = variable(package)?;
            let set = self.matching(var, |held| held.version == *version);
            if set.is_empty() {
                return None;
            }
            terms.push(Term { var, set });
        }
        for ((from, source, name, requirement), bucket) in &cycle.bindings {
            let parent = match from {
                Some(package) => variable(package)?,
                None => 0,
            };
            let package = self.known(source, *name)?;
            let key = Key::Choice(parent, package, requirement.clone());
            if let Some(&var) = self.lookup.get(&key) {
                let index = self.list(var).iter().position(|&to| self.bucket(to).1 == *bucket)?;
                terms.push(Term {
                    var,
                    set: self.one(var, index),
                });
            } else {
                let entry = &self.packages[package as usize];
                for &(other, (start, end)) in &entry.buckets {
                    if other != *bucket
                        && self.lists[start as usize..end as usize].iter().any(|&at| {
                            self.prefer.takes(
                                (source, *name),
                                requirement.as_ref(),
                                &entry.candidates[at as usize].version,
                            )
                        })
                    {
                        return None;
                    }
                }
            }
        }
        Some(terms)
    }

    /// Keeps the candidates of the new package variable `var` of `package` that the request prefers, and whether it goes
    /// first.
    fn prefer(&mut self, var: u32, package: u32) {
        let package = &self.packages[package as usize];
        if let Some(place) = self.prefer.place(package.name) {
            self.first.insert(var, place);
        }
        if self.prefer.lowest.contains(&(package.source.clone(), package.name)) {
            self.lowest.insert(var);
        }
        // First try a release that drops an edge of the failed unit path. Ancestors can
        // enable optional edges, but changing them first can repeat the same cycle many times.
        for cycle in self.prefer.cycles.iter().rev() {
            for &(from, to) in &cycle.path {
                let (origin, parent, bucket) = &cycle.versions[from].0;
                if *parent != package.name || *bucket != self.bucket(var).1 || *origin != package.source {
                    continue;
                }
                let ((source, name, _), version) = &cycle.versions[to];
                let alternatives = self.matching(var, |candidate| {
                    !candidate
                        .deps
                        .iter()
                        .filter_map(validate::want)
                        .any(|(origin, dep, req, ..)| {
                            dep == *name && origin == source && self.prefer.takes((source, *name), req, version)
                        })
                });
                if !alternatives.is_empty() && alternatives.len() < self.size(var) {
                    self.first.insert(var, 0);
                    self.preferred.insert(var, alternatives);
                    return;
                }
            }
        }
        let locked = self.prefer.versions(&package.source, package.name);
        if locked.is_empty() {
            return;
        }
        let mut set = Set::new(self.size(var) + 1);
        for (index, &at) in self.list(var).iter().enumerate() {
            if locked.contains(&package.candidates[at as usize].version) {
                set.insert(solve::value(index));
            }
        }
        if !set.is_empty() {
            self.preferred.insert(var, set);
        }
    }

    /// Rules for new package variable `var`, bucket `bucket` of `package`. Excludes other same-name buckets forbidden
    /// by duplicate policy. Excludes packages or members sharing a `links` value.
    fn rules(&mut self, var: u32, package: u32, bucket: Bucket) {
        let name = self.packages[package as usize].name;
        let others = (self.named.as_ref())
            .and_then(|named| named.get(&name))
            .cloned()
            .unwrap_or_default();
        for other in others {
            let Key::Package(_, held) = self.vars[other as usize].key else {
                continue;
            };
            if (self.request).forbids(&self.names.read(), name, bucket, held, self.now) {
                let cause = self.fact(Fact::Duplicate(name));
                let terms = vec![
                    Term {
                        var,
                        set: self.present(var),
                    },
                    Term {
                        var: other,
                        set: self.present(other),
                    },
                ];
                self.rules.push(Incompatibility { terms, cause });
            }
        }
        if let Some(named) = &mut self.named {
            named.entry(name).or_default().push(var);
        }
        let mut values: Vec<Sym> = (0..self.size(var)).filter_map(|index| self.links(var, index)).collect();
        // By their text, which the inputs alone fix, never by the order in which names were interned.
        let names = self.names.read();
        values.sort_by(|a, b| names.text(*a).cmp(names.text(*b)));
        drop(names);
        values.dedup();
        for links in values {
            let mine = Term {
                var,
                set: self.linking(var, links),
            };
            if self.request.roots.iter().any(|member| member.links == Some(links)) {
                let cause = self.fact(Fact::Links(links));
                self.rules.push(Incompatibility {
                    terms: vec![mine.clone()],
                    cause,
                });
            }
            for other in self.linked.get(&links).cloned().unwrap_or_default() {
                let cause = self.fact(Fact::Links(links));
                let theirs = Term {
                    var: other,
                    set: self.linking(other, links),
                };
                self.rules.push(Incompatibility {
                    terms: vec![mine.clone(), theirs],
                    cause,
                });
            }
            self.linked.entry(links).or_default().push(var);
        }
    }

    fn links(&self, var: u32, index: usize) -> Option<Sym> {
        let (candidates, at) = self.candidates(var, index);
        candidates[at].links
    }

    fn linking(&self, var: u32, links: Sym) -> Set {
        let mut set = Set::new(self.size(var) + 1);
        for index in (0..self.size(var)).filter(|&index| self.links(var, index) == Some(links)) {
            set.insert(solve::value(index));
        }
        set
    }

    /// The package variable of `var`: itself, or the package of a feature, `default`, or dependency variable.
    fn of(&self, var: u32) -> u32 {
        match self.vars[var as usize].key {
            Key::Feature(package, _) | Key::Default(package) | Key::Dep(package, _) => package,
            _ => var,
        }
    }

    /// The candidates of the package of package variable `var`, and the index there of its candidate `index`.
    fn candidates(&self, var: u32, index: usize) -> (Arc<[Candidate]>, usize) {
        let package = &self.packages[self.bucket(var).0 as usize];
        (Arc::clone(&package.candidates), self.list(var)[index] as usize)
    }

    /// The candidates of package or choice variable `var`.
    fn list(&self, var: u32) -> &[u32] {
        let (start, end) = self.vars[var as usize].candidates;
        &self.lists[start as usize..end as usize]
    }

    fn known(&self, source: &Source, name: Sym) -> Option<u32> {
        (self.by_name.get(&name))
            .and_then(|known| known.iter().find(|(other, _)| other == source))
            .map(|&(_, package)| package)
    }

    /// The newest kept candidate that matches an edge, in reverse index order.
    fn newest_kept<'s>(
        &'s self,
        source: &Source,
        name: Sym,
        accepts: impl Fn(&Version) -> bool,
    ) -> Option<&'s Version> {
        let package = &self.packages[self.known(source, name)? as usize];
        package
            .buckets
            .iter()
            .rev()
            .flat_map(|(_, (start, end))| self.lists[*start as usize..*end as usize].iter().rev())
            .map(|&at| &package.candidates[at as usize].version)
            .find(|version| accepts(version))
    }

    fn patch(&self, source: &Source, name: Sym) -> Option<&'a Patch> {
        if self.request.patches.is_empty() {
            return None;
        }
        self.request.patch(&self.names.read(), source, name)
    }

    /// Select the source of an edge. A member needs no external record. An error requests one missing index entry.
    fn target<'s>(
        &self,
        (source, name, requirement): (&'s Source, Sym, Option<&VersionReq>),
        patch: Option<&'s Patch>,
    ) -> Result<Option<&'s Source>, &'s Source>
    where
        'a: 's,
    {
        let request = self.request;
        let original = request.indexed(source);
        let Some(patch) = patch else {
            return Ok(Some(original));
        };
        if let Some(member) = request.patch_member(patch) {
            return Ok(
                (member.name != name || !patch.accepts(requirement, member.version.as_ref())).then_some(original),
            );
        }
        if self.known(&patch.source, name).is_none() {
            return Err(&patch.source);
        }
        let Some(candidate) =
            self.newest_kept(&patch.source, name, |version| patch.accepts(requirement, Some(version)))
        else {
            return Ok(Some(original));
        };
        let wins = match patch.preferred(self.prefer, (original, name, requirement), candidate) {
            Some(wins) => wins,
            None if self.known(original, name).is_none() => return Err(original),
            None => self
                .newest_kept(original, name, |v| self.prefer.takes((original, name), requirement, v))
                .is_none_or(|published| candidate >= published),
        };
        Ok(Some(if wins { &patch.source } else { original }))
    }

    /// Prefetch only the first source that can decide the edge.
    fn soon(&mut self, (source, name, requirement, features, default): Written<'_>) {
        let source = match self.target((source, name, requirement), self.patch(source, name)) {
            Ok(None) => return,
            Ok(Some(source)) | Err(source) => source,
        };
        if self.known(source, name).is_none() {
            self.index.want((source, name, requirement, features, default));
        }
    }

    /// Each missing entry loads once. Only the replacement and its original registry can be missing.
    fn package(
        &mut self,
        edge: (&Source, Sym, Option<&VersionReq>),
        patch: Option<&Patch>,
    ) -> Result<Option<u32>, Diagnostic> {
        match self.target(edge, patch) {
            Ok(None) => Ok(None),
            Ok(Some(source)) => self.load(source, edge.1).map(Some),
            Err(missing) => {
                self.load(missing, edge.1)?;
                self.package(edge, patch)
            }
        }
    }

    /// The package of `name` from `source`, read and filtered once.
    fn load(&mut self, source: &Source, name: Sym) -> Result<u32, Diagnostic> {
        if let Some(package) = self.known(source, name) {
            return Ok(package);
        }
        let versions = self.index.versions(source, name)?;
        let candidates = Arc::clone(versions.candidates());
        let filtered = self
            .request
            .filter(&self.names.read(), &candidates, self.now, self.prefer)?;
        self.warnings.extend(filtered.warnings);
        // The record holds its versions oldest first, so the kept ones are in order.
        let mut buckets: Vec<(Bucket, Run)> = Vec::new();
        for index in (0..candidates.len()).filter(|&index| filtered.kept[index]) {
            let bucket = candidates[index].version.compat_bucket();
            let end = narrow(self.lists.len() + 1);
            match buckets.last_mut() {
                Some((last, run)) if *last == bucket => run.1 = end,
                _ => buckets.push((bucket, (end - 1, end))),
            }
            self.lists.push(narrow(index));
        }
        let package = narrow(self.packages.len());
        self.packages.push(Package {
            source: source.clone(),
            name,
            versions,
            candidates,
            buckets,
        });
        self.by_name.entry(name).or_default().push((source.clone(), package));
        Ok(package)
    }

    /// Package variables for `package` buckets with versions accepted by `version`. Gives each variable with its
    /// matching version set as a run of [`Encoding::sets`]. Built once for each requirement.
    fn matched(&mut self, package: u32, version: Option<&VersionReq>) -> Run {
        let matches = self.packages[package as usize].versions.matches(version);
        let key = (package, Arc::as_ptr(&matches) as usize);
        if let Some(&run) = self.matched.get(&key) {
            return run;
        }
        let loaded = &self.packages[package as usize];
        let pin = (self.prefer.pinned(&loaded.source, loaded.name))
            .filter(|&pin| self.prefer.takes((&loaded.source, loaded.name), version, pin))
            .and_then(|pin| loaded.candidates.iter().position(|candidate| candidate.version == *pin));
        let start = narrow(self.sets.len());
        for position in 0..self.packages[package as usize].buckets.len() {
            let (bucket, (first, end)) = self.packages[package as usize].buckets[position];
            let members = &self.lists[first as usize..end as usize];
            let mut set = Set::new(members.len() + 1);
            for (member, &index) in members.iter().enumerate() {
                if matches.contains(Id::from_index(index as usize).expect("a version index"))
                    || pin == Some(index as usize)
                {
                    set.insert(solve::value(member));
                }
            }
            if !set.is_empty() {
                let var = self.var(Key::Package(package, bucket), (first, end));
                self.sets.push((var, set));
            }
        }
        let run = (start, narrow(self.sets.len()));
        self.matched.insert(key, run);
        run
    }

    /// The incompatibilities of an edge of `from`, the dependent variable or the root, that requires `want` when each
    /// term of `when` holds, with `cause`. An edge that matches more than one bucket takes one through its choice
    /// variable, and its features and `default` hold on that bucket. Returns the package of the edge, the buckets that
    /// it matches, and its choice: `None` for an edge to a member.
    fn want(
        &mut self,
        when: &[Term],
        from: u32,
        (source, name, version, features, default): Written<'_>,
        cause: Cause,
        out: &mut Vec<Incompatibility>,
    ) -> Result<Option<(u32, Run, Option<u32>)>, Diagnostic> {
        let patch = self.patch(source, name);
        let Some(package) = self.package((source, name, version), patch)? else {
            return Ok(None);
        };
        // A second registry can also supply unrelated edges. The patch version constrains only this edge.
        let limit = patch
            .filter(|patch| patch.source == self.packages[package as usize].source)
            .and_then(|patch| patch.version.as_ref());
        let (start, end) = self.matched(package, version);
        let count = (end - start) as usize;
        let choice = match count {
            // No version matches: the conditions cannot hold.
            0 => {
                out.push(Incompatibility {
                    terms: when.to_vec(),
                    cause,
                });
                return Ok(Some((package, (start, end), None)));
            }
            1 => None,
            _ => {
                let key = Key::Choice(from, package, version.cloned());
                let choice = match self.lookup.get(&key) {
                    Some(&choice) => choice,
                    None => {
                        let first = narrow(self.lists.len());
                        let buckets = self.sets[start as usize..end as usize].iter().map(|(var, _)| *var);
                        self.lists.extend(buckets);
                        self.var(key, (first, narrow(self.lists.len())))
                    }
                };
                self.vars[choice as usize].direct |= from == 0;
                // The choice is present: it is not absent.
                let mut terms = Vec::with_capacity(when.len() + 1);
                terms.extend_from_slice(when);
                terms.push(Term {
                    var: choice,
                    set: self.one(choice, count),
                });
                out.push(Incompatibility { terms, cause });
                Some(choice)
            }
        };
        let policy = &self.request.policy;
        let parent = if policy.denied.is_empty() {
            None
        } else if from != 0 {
            Some(self.packages[self.bucket(from).0 as usize].name)
        } else if let Cause::Fact(at) = cause
            && let Fact::Requirement(index) = self.facts[at as usize]
        {
            Some(self.request.roots[self.request.requirements[index as usize].member as usize].name)
        } else {
            None
        };
        for bucket in 0..count {
            let (var, set) = &self.sets[start as usize + bucket];
            let (var, mut outside) = (*var, set.complement());
            let mut excluded = false;
            if let Some(limit) = limit {
                outside.union_with(&self.matching(var, |c| !limit.matches(&c.version)));
                excluded = outside.len() == self.size(var) + 1;
            }
            if let Some(parent) = parent {
                for ban in policy.edge_bans(parent, name, self.now) {
                    outside.union_with(
                        &self.matching(var, |c| ban.version.as_ref().is_none_or(|r| r.matches(&c.version))),
                    );
                    excluded = outside.len() == self.size(var) + 1;
                    if excluded {
                        break;
                    }
                }
            }
            self.vars[var as usize].direct |= from == 0 && choice.is_none();
            let taken = choice.map(|choice| Term {
                var: choice,
                set: self.one(choice, bucket),
            });
            if excluded {
                let mut terms = when.to_vec();
                terms.extend(taken);
                out.push(Incompatibility { terms, cause });
                continue;
            }
            // The package, then `default` where the edge asks for it, then each feature.
            for ask in 0..1 + usize::from(default) + features.len() {
                let target = match ask {
                    0 => var,
                    1 if default => self.var(Key::Default(var), (0, 0)),
                    _ => self.var(Key::Feature(var, features[ask - 1 - usize::from(default)]), (0, 0)),
                };
                let mut terms = Vec::with_capacity(when.len() + 2);
                terms.extend_from_slice(when);
                terms.extend(taken.clone());
                terms.push(Term {
                    var: target,
                    set: outside.clone(),
                });
                out.push(Incompatibility { terms, cause });
            }
        }
        Ok(Some((package, (start, end), choice)))
    }

    /// Rule 9 for an edge of `from`, of `member` for the root, that `want` bound with `cause` when `when` holds: with
    /// each earlier edge of that dependent on the same package, neither takes a bucket older than one that the other
    /// binds at a version that it matches. So the lock, which records no choice, derives each one.
    fn siblings(
        &mut self,
        (from, member): (u32, u32),
        when: &Term,
        bound: Option<(u32, Run, Option<u32>)>,
        cause: Cause,
        out: &mut Vec<Incompatibility>,
    ) {
        let Some((package, run, choice)) = bound else {
            return;
        };
        let new = (when.clone(), run, choice, cause);
        let edges = self.siblings.entry((from, member, package)).or_default();
        let earlier = std::mem::take(edges);
        for old in &earlier {
            self.newest(&new, old, out);
            self.newest(old, &new, out);
            self.together((old, &new), out);
        }
        let edges = self.siblings.entry((from, member, package)).or_default();
        *edges = earlier;
        edges.push(new);
    }

    /// Whether the edges that `decided` holds lead from the package variable `start` to `end`.
    fn leads(&self, start: u32, end: u32, decided: &[Option<u32>]) -> bool {
        start == end
            || reaches(decided.len(), start, end, |from| {
                self.siblings
                    .range((from, 0, 0)..(from + 1, 0, 0))
                    .flat_map(|(_, e)| e)
                    .filter_map(|(when, (first, _), choice, _)| {
                        let at = decided[when.var as usize]?;
                        let bucket = choice.map_or(Some(0), |choice| decided[choice as usize])?;
                        when.set
                            .contains(solve::value(at as usize))
                            .then(|| self.sets[(first + bucket) as usize].0)
                    })
            })
    }

    /// A proposed version has no facts yet. Follow only unconditional library edges with a single known bucket.
    /// This changes preference only. Planning still decides which units must build together.
    fn closes(&self, var: u32, proposed: usize, decided: &[Option<u32>]) -> bool {
        let version = |at: u32| {
            let index = if at == var {
                proposed
            } else {
                decided[at as usize]? as usize
            };
            let package = &self.packages[self.bucket(at).0 as usize];
            Some(&package.candidates[self.list(at)[index] as usize])
        };
        reaches(decided.len(), var, var, |from| {
            version(from).into_iter().flat_map(|c| &c.deps).filter_map(|dep| {
                let spec = dep.spec();
                if dep.class != DepClass::Normal
                    || dep.krate.is_some()
                    || spec.optional
                    || spec.when.is_some()
                    || spec.artifact.is_some()
                {
                    return None;
                }
                let (source, name, req, ..) = validate::want(dep)?;
                let source = self.target((source, name, req), self.patch(source, name)).ok()??;
                let package = self.known(source, name)?;
                let [(bucket, _)] = self.packages[package as usize].buckets.as_slice() else {
                    return None;
                };
                let &to = self.lookup.get(&Key::Package(package, *bucket))?;
                self.prefer
                    .takes((source, name), req, &version(to)?.version)
                    .then_some(to)
            })
        })
    }

    /// Rule 10 for the requirements of the edges `first` and `second` of the root on one package: when they apply
    /// together, neither takes a bucket that the other does not take. Edges with one requirement share their choice.
    /// Two requirements that only a test crate links together and that match no common bucket state nothing.
    fn together(&mut self, (first, second): (&Sibling, &Sibling), out: &mut Vec<Incompatibility>) {
        let ((when, (start, end), choice, Cause::Fact(a)), (other, (from, to), chosen, Cause::Fact(b))) =
            (first, second)
        else {
            return;
        };
        let (&Fact::Requirement(x), &Fact::Requirement(y)) = (&self.facts[*a as usize], &self.facts[*b as usize])
        else {
            return;
        };
        let (a, b) = (
            &self.request.requirements[x as usize],
            &self.request.requirements[y as usize],
        );
        if !validate::together(a, b) || choice.is_some_and(|choice| *chosen == Some(choice)) {
            return;
        }
        let bucket = |at: u32| self.sets[at as usize].0;
        if validate::tested(a, b) && !(*start..*end).any(|at| (*from..*to).any(|taken| bucket(taken) == bucket(at))) {
            return;
        }
        let mut cause = None;
        for at in 0..(end - start) as usize {
            let var = self.sets[*start as usize + at].0;
            for taken in 0..(to - from) as usize {
                if self.sets[*from as usize + taken].0 == var {
                    continue;
                }
                let picks = [(*choice, at), (*chosen, taken)].map(|(choice, at)| {
                    choice.map(|choice| Term {
                        var: choice,
                        set: self.one(choice, at),
                    })
                });
                let mut terms: Vec<Term> = vec![when.clone()];
                for term in std::iter::once(other.clone()).chain(picks.into_iter().flatten()) {
                    match terms.iter_mut().find(|held| held.var == term.var) {
                        Some(held) => drop(held.set.intersect_with(&term.set)),
                        None => terms.push(term),
                    }
                }
                let cause = *cause.get_or_insert_with(|| self.fact(Fact::Together(x, y)));
                out.push(Incompatibility { terms, cause });
            }
        }
    }

    /// The edge `taker` takes no bucket older than one that the edge `binder` binds at a version that `taker` accepts:
    /// a version that it matches, which declares each feature that it asks ([`validate::asked`]).
    fn newest(&mut self, taker: &Sibling, binder: &Sibling, out: &mut Vec<Incompatibility>) {
        let (when, (start, end), Some(choice), Cause::Fact(fact)) = taker else {
            return;
        };
        let (other, binds, chosen, Cause::Fact(sibling)) = binder else {
            return;
        };
        // Edges with one requirement share their choice.
        if *chosen == Some(*choice) {
            return;
        }
        for (when, asked) in self.asking(when, *fact) {
            for at in 1..(end - start) as usize {
                let var = self.sets[*start as usize + at].0;
                let Some(taken) = (binds.0..binds.1).position(|bucket| self.sets[bucket as usize].0 == var) else {
                    continue;
                };
                let mut matched = self.sets[*start as usize + at].1.clone();
                matched.intersect_with(&self.matching(var, |candidate| validate::accepts(candidate, &asked)));
                let mut older = Set::new(self.size(*choice) + 1);
                for index in 0..at {
                    older.insert(solve::value(index));
                }
                let binding = chosen.map(|chosen| Term {
                    var: chosen,
                    set: self.one(chosen, taken),
                });
                let mut terms: Vec<Term> = Vec::with_capacity(5);
                let stated = [when.clone(), other.clone()].into_iter();
                for term in stated
                    .chain([
                        Term {
                            var: *choice,
                            set: older,
                        },
                        Term { var, set: matched },
                    ])
                    .chain(binding)
                {
                    match terms.iter_mut().find(|held| held.var == term.var) {
                        Some(held) => drop(held.set.intersect_with(&term.set)),
                        None => terms.push(term),
                    }
                }
                // Terms that cannot hold together state nothing: two edges of no common version.
                if terms.iter().all(|term| !term.set.is_empty()) {
                    let facts = [
                        self.facts[*fact as usize].clone(),
                        self.facts[*sibling as usize].clone(),
                    ];
                    let cause = self.fact(Fact::Newest(Box::new(facts)));
                    out.push(Incompatibility { terms, cause });
                }
            }
        }
    }

    /// The versions of `when`, of the dependent of the edge or the requirement of `fact`, in parts that ask one set of
    /// features of the version that it binds, each with that set ([`validate::asked`]).
    fn asking(&self, when: &Term, fact: u32) -> Vec<(Term, Vec<Sym>)> {
        let names = self.names.read();
        match &self.facts[fact as usize] {
            Fact::Requirement(index) => {
                let dep = &self.request.requirements[*index as usize].dep;
                vec![(when.clone(), validate::asked(&names, dep, None))]
            }
            Fact::Edge(_, edge) => {
                let mut parts: Vec<(Term, Vec<Sym>)> = Vec::new();
                // An optional edge holds on its optional dependency, which has the candidates of its package.
                for value in validate::values(&when.set) {
                    let (candidates, index) = self.candidates(self.of(when.var), value);
                    let Some(dep) = candidates[index].deps.get(*edge as usize) else {
                        continue;
                    };
                    let asked = validate::asked(&names, dep, Some(&candidates[index]));
                    match parts.iter_mut().find(|(_, held)| *held == asked) {
                        Some((term, _)) => drop(term.set.insert(solve::value(value))),
                        None => parts.push((
                            Term {
                                var: when.var,
                                set: self.one(when.var, value),
                            },
                            asked,
                        )),
                    }
                }
                parts
            }
            _ => Vec::new(),
        }
    }

    /// The set of `var` that holds its candidate `index` alone. The index after its last candidate is absent.
    fn one(&self, var: u32, index: usize) -> Set {
        let mut set = Set::new(self.size(var) + 1);
        set.insert(solve::value(index));
        set
    }

    /// The set of `var` that holds each of its candidates: the variable is present.
    fn present(&self, var: u32) -> Set {
        self.one(var, self.size(var)).complement()
    }

    /// The edge groups of package or dependency variable `var`, with the candidates that have each edge.
    /// A group takes its number at its first kept version, in the order of the edges.
    fn group(&mut self, var: u32) {
        let of = self.of(var);
        let name = match self.vars[var as usize].key {
            Key::Dep(_, name) => Some(name),
            _ => None,
        };
        let (package, _) = self.bucket(of);
        let versions = &self.packages[package as usize].versions;
        let (first, end) = self.vars[of as usize].candidates;
        let candidates = &self.lists[first as usize..end as usize];
        let size = candidates.len();
        let edges: usize = candidates
            .iter()
            .map(|&index| versions.edges(index as usize, name).count())
            .sum();
        if edges == 0 {
            return;
        }
        let mut groups = Groups {
            all: Vec::new(),
            of: Vec::with_capacity(edges),
            starts: Vec::with_capacity(size + 1),
        };
        let local = &mut self.local;
        local.clear();
        local.resize(versions.groups(), None);
        for (position, &index) in candidates.iter().enumerate() {
            let index = index as usize;
            let begin = groups.of.len();
            groups.starts.push(narrow(begin));
            for (edge, shared) in versions.edges(index, name) {
                let group = local[shared as usize].get_or_insert_with(|| {
                    groups
                        .all
                        .push((shared, Set::new(size + 1), (narrow(position), edge), false));
                    NonZeroU32::new(narrow(groups.all.len())).expect("a group was just added")
                });
                let group = group.get() - 1;
                if groups.all[group as usize].1.insert(solve::value(position)) {
                    groups.of.push(group);
                }
            }
            groups.of[begin..].sort_unstable();
        }
        groups.starts.push(narrow(groups.of.len()));
        self.groups.push(groups);
        self.vars[var as usize].groups = NonZeroU32::new(narrow(self.groups.len()));
    }

    /// Emits each edge group of `candidate` of `var` once. On a retry, also emits groups whose targets are loaded.
    /// Returns whether the candidate has an edge group.
    fn edges(
        &mut self,
        var: u32,
        candidate: usize,
        requested: usize,
        out: &mut Vec<Incompatibility>,
    ) -> Result<bool, Diagnostic> {
        if requested == 1 {
            self.group(var);
        }
        let Some(slot) = self.vars[var as usize].groups else {
            return Ok(false);
        };
        let at = slot.get() as usize - 1;
        let package = self.of(var);
        let versions = Arc::clone(&self.packages[self.bucket(package).0 as usize].versions);
        let mut groups = std::mem::take(&mut self.groups[at]);
        let (start, end) = (groups.starts[candidate], groups.starts[candidate + 1]);
        let current = &groups.of[start as usize..end as usize];
        for &group in current {
            self.soon(versions.want(groups.all[group as usize].0));
        }
        let extra = if requested == 2 { groups.all.len() } else { 0 };
        // Finish the requested candidate first. Then expose the other groups without reading a new index file.
        let indices = current.iter().map(|&id| id as usize);
        for (position, group) in indices.chain(0..extra).enumerate() {
            let (shared, set, (first, edge), done) = &mut groups.all[group];
            if *done {
                continue;
            }
            let want = versions.want(*shared);
            if position >= current.len() {
                let (source, name, requirement, ..) = want;
                let target = self
                    .target((source, name, requirement), self.patch(source, name))
                    .ok()
                    .flatten();
                if target.and_then(|source| self.known(source, name)).is_none() {
                    continue;
                }
            }
            *done = true;
            let (candidates, index) = self.candidates(package, *first as usize);
            let cause = self.fact(Fact::Edge(candidates[index].version.clone(), *edge));
            let when = [Term { var, set: set.clone() }];
            match self.want(&when, package, want, cause, out) {
                Ok(bound) => self.siblings((package, 0), &when[0], bound, cause, out),
                Err(stop) => {
                    self.groups[at] = groups;
                    return Err(stop);
                }
            }
        }
        self.groups[at] = groups;
        Ok(start != end)
    }
}

impl<I: Index> Problem for Encoding<'_, I> {
    type Stop = Stop;

    fn vars(&self) -> usize {
        self.vars.len()
    }

    fn size(&self, var: u32) -> usize {
        match self.vars[var as usize].key {
            Key::Root => 1,
            _ => self.list(self.of(var)).len(),
        }
    }

    fn facts(
        &mut self,
        var: u32,
        candidate: usize,
        requested: usize,
        out: &mut Vec<Incompatibility>,
    ) -> Result<(), Stop> {
        let mut when = [Term {
            var,
            set: self.one(var, candidate),
        }];
        match self.vars[var as usize].key {
            Key::Root => {
                let request = self.request;
                for requirement in &request.requirements {
                    let spec = requirement.dep.spec();
                    if let Some(written) = Want::of(&requirement.dep, &spec.features, spec.default_features) {
                        self.soon(written);
                    }
                }
                for (index, requirement) in request.requirements.iter().enumerate() {
                    let spec = requirement.dep.spec();
                    if let Some(want) = Want::of(&requirement.dep, &spec.features, spec.default_features) {
                        let cause = self.fact(Fact::Requirement(narrow(index)));
                        let bound = self.want(&when, 0, want, cause, out)?;
                        self.siblings((0, requirement.member), &when[0], bound, cause, out);
                    }
                }
            }
            Key::Package(..) => {
                self.edges(var, candidate, requested, out)?;
            }
            Key::Default(package) => {
                self.tie(var, package, candidate, requested, out);
                let (candidates, index) = self.candidates(package, candidate);
                let default = self.names.read().get(b"default");
                let has = default
                    .filter(|&default| (candidates[index].features.iter()).any(|feature| feature.name == default));
                if let Some(default) = has {
                    if requested > 1 {
                        when[0].set = self.matching(var, |candidate| {
                            candidate.features.iter().any(|feature| feature.name == default)
                        });
                    }
                    let target = self.var(Key::Feature(package, default), (0, 0));
                    let cause = self.fact(Fact::Default);
                    let required = Term {
                        var: target,
                        set: when[0].set.complement(),
                    };
                    out.push(Incompatibility {
                        terms: vec![when[0].clone(), required],
                        cause,
                    });
                }
            }
            Key::Feature(package, feature) => {
                self.tie(var, package, candidate, requested, out);
                self.feature(var, package, feature, candidate, requested > 1, out)?;
            }
            Key::Dep(package, name) => {
                self.tie(var, package, candidate, requested, out);
                if !self.edges(var, candidate, requested, out)? {
                    let lacks = |candidate: &Candidate| !candidate.deps.iter().any(|dep| optional(dep, name));
                    self.missing(var, lacks, out);
                }
                let waiting = self
                    .conditional
                    .insert((var, narrow(candidate)), ConditionalState::Expanded);
                if let Some(ConditionalState::Waiting(requests)) = waiting {
                    for request in requests {
                        self.conditional(candidate, request, out)?;
                    }
                }
            }
            // A choice states its facts with the edge that makes it.
            Key::Choice(..) => {}
        }
        out.append(&mut self.rules);
        Ok(())
    }

    fn rank(&self, var: u32, (left, count): (&Set, u32), conflicts: u32, decided: &[Option<u32>]) -> Rank {
        // A choice of more than one bucket goes last, so it can take a bucket that the solution holds. A choice with
        // such a bucket goes after each choice with none, which brings a bucket: it then takes the newest bucket that
        // the solution holds, as Cargo takes the newest. The choice of a package that goes first with its bucket
        // (`sr add`) goes first.
        let choice = matches!(self.vars[var as usize].key, Key::Choice(..));
        let held = || {
            let buckets = self.list(var);
            (left.iter()).any(|bucket| {
                decided
                    .get(buckets[bucket.index()] as usize)
                    .is_some_and(Option::is_some)
            })
        };
        // An explicit update or a repair goes first, then a preferred version that is left.
        let first = self.first.get(&var).copied();
        let locked = self.preferred.get(&var).is_some_and(|set| !set.is_disjoint(left));
        let class = match (first.is_some(), locked, count, choice, self.vars[var as usize].direct) {
            (true, ..) => 0,
            (_, true, ..) => 1,
            (.., 1, _, _) => 2,
            // Each other package first bounds one that takes its lowest version.
            _ if self.lowest.contains(&self.of(var)) => 7,
            (.., true, _) => 5 + u8::from(held()),
            (.., true) => 3,
            _ => 4,
        };
        (class, first.unwrap_or(u32::MAX - conflicts), count, var)
    }

    fn pick(&self, var: u32, left: &Set, decided: &[Option<u32>]) -> usize {
        let newest = left.last().expect("a variable to decide has a value left").index();
        let fallback = |package: u32| {
            let entry = &self.packages[package as usize];
            if self.prefer.takes_lowest(&entry.source, entry.name) {
                left.iter()
                    .next()
                    .expect("a variable to decide has a value left")
                    .index()
            } else {
                newest
            }
        };
        match self.vars[var as usize].key {
            // A feature, `default`, or dependency variable takes the version of its package, as its tie forces.
            Key::Feature(package, _) | Key::Default(package) | Key::Dep(package, _) => (decided[package as usize])
                .map(|held| held as usize)
                .filter(|&held| Id::from_index(held).is_some_and(|held| left.contains(held)))
                .unwrap_or_else(|| match self.lowest.contains(&package) {
                    true => fallback(self.bucket(package).0),
                    false => newest,
                }),
            // A choice keeps the bucket that the read lock binds for its edge. Else it prefers a bucket that the solution
            // holds, then one with a preferred version, then the newest. Cargo refuses packages that form a cycle, so it
            // prefers no bucket that closes one.
            Key::Choice(from, package, ref requirement) => {
                let buckets = self.list(var);
                let entry = &self.packages[package as usize];
                let dependent = (from != 0).then(|| self.identity(from));
                let bound = (self.prefer).bound(dependent, (&entry.source, entry.name), requirement.as_ref());
                let kept = (left.iter())
                    .filter(|bucket| match self.vars[buckets[bucket.index()] as usize].key {
                        Key::Package(_, bucket) => bound.contains(&bucket),
                        _ => false,
                    })
                    .last();
                if let Some(kept) = kept {
                    return kept.index();
                }
                if self.prefer.lowest.contains(&(entry.source.clone(), entry.name)) {
                    return fallback(package);
                }
                let held = (left.iter())
                    .filter(|bucket| {
                        let held = buckets[bucket.index()];
                        decided[held as usize].is_some() && !self.leads(held, from, decided)
                    })
                    .last();
                let locked = || {
                    (left.iter())
                        .filter(|bucket| self.preferred.contains_key(&buckets[bucket.index()]))
                        .last()
                };
                held.or_else(locked).map_or_else(|| fallback(package), Id::index)
            }
            // Keep a lock preference. For a fresh selection prefer the newest version without a required cycle.
            Key::Package(package, _) => {
                if let Some(held) = self
                    .preferred
                    .get(&var)
                    .and_then(|set| set.iter().filter(|&i| left.contains(i)).last())
                {
                    return held.index();
                }
                let first = fallback(package);
                if first != newest || newest == 0 || left.len() == 1 || !self.closes(var, newest, decided) {
                    return first;
                }
                (0..newest)
                    .rev()
                    .find(|&at| left.contains(solve::value(at)) && !self.closes(var, at, decided))
                    .unwrap_or(newest)
            }
            _ => newest,
        }
    }

    fn proceed(&self) -> Result<(), Stop> {
        match crate::sys::rt::interrupted() {
            true => Err(Stop::Interrupted),
            false => Ok(()),
        }
    }
}

impl<I: Index> Encoding<'_, I> {
    /// What each variable stands for, in the identities of the records.
    pub(super) fn subjects(&self) -> Vec<Subject> {
        (0..self.vars.len()).map(|var| self.subject(narrow(var))).collect()
    }

    /// The package and choice decisions. The validator derives features and dependencies independently.
    pub(super) fn decided(&self, values: &[Option<u32>]) -> Vec<(Subject, u32)> {
        (values.iter().enumerate())
            .filter_map(|(var, value)| {
                let value = (*value)?;
                matches!(self.vars[var].key, Key::Package(..) | Key::Choice(..))
                    .then(|| (self.subject(narrow(var)), value))
            })
            .collect()
    }

    fn subject(&self, var: u32) -> Subject {
        match &self.vars[var as usize].key {
            Key::Root => Subject::Root,
            Key::Package(..) => Subject::Package(self.identity(var)),
            Key::Feature(of, feature) => Subject::Feature(self.identity(*of), *feature),
            Key::Default(of) => Subject::Default(self.identity(*of)),
            Key::Dep(of, name) => Subject::Dep(self.identity(*of), *name),
            Key::Choice(from, package, requirement) => {
                let entry = &self.packages[*package as usize];
                let dependent = (*from != 0).then(|| self.identity(*from));
                Subject::Choice(dependent, entry.source.clone(), entry.name, requirement.clone())
            }
        }
    }

    /// The package and the bucket of package variable `var`.
    fn bucket(&self, var: u32) -> (u32, Bucket) {
        match self.vars[var as usize].key {
            Key::Package(package, bucket) => Some((package, bucket)),
            _ => None,
        }
        .expect("a package variable")
    }

    /// The source, name, and bucket of package variable `var`.
    fn identity(&self, var: u32) -> validate::Package {
        let (package, bucket) = self.bucket(var);
        let entry = &self.packages[package as usize];
        (entry.source.clone(), entry.name, bucket)
    }

    /// The candidates of `var` whose records satisfy `holds`.
    fn matching(&self, var: u32, holds: impl Fn(&Candidate) -> bool) -> Set {
        let of = self.of(var);
        let candidates = &self.packages[self.bucket(of).0 as usize].candidates;
        let list = self.list(of);
        let mut set = Set::new(list.len() + 1);
        for (position, &at) in list.iter().enumerate() {
            if holds(&candidates[at as usize]) {
                set.insert(solve::value(position));
            }
        }
        set
    }

    /// Excludes each candidate of `var` without its feature or optional dependency. One conflict removes them all.
    fn missing(&mut self, var: u32, lacks: impl Fn(&Candidate) -> bool, out: &mut Vec<Incompatibility>) {
        let set = self.matching(var, lacks);
        let cause = self.fact(Fact::Missing);
        out.push(Incompatibility {
            terms: vec![Term { var, set }],
            cause,
        });
    }

    /// The fact that a feature, `default`, or dependency variable `var` at `candidate` takes the package at it too.
    fn tie(&mut self, var: u32, package: u32, candidate: usize, requested: usize, out: &mut Vec<Incompatibility>) {
        if requested == 1 {
            let cause = self.fact(Fact::Tie);
            out.push(Incompatibility {
                terms: vec![
                    Term {
                        var,
                        set: self.one(var, candidate),
                    },
                    Term {
                        var: package,
                        set: self.one(package, candidate).complement(),
                    },
                ],
                cause,
            });
        } else if requested == 2 {
            // Equal bits identify equal versions. Each partition excludes absent.
            let size = self.size(var);
            for bit in 0..(usize::BITS - (size - 1).leading_zeros()) {
                for high in [false, true] {
                    let mut set = Set::new(size + 1);
                    for at in 0..size {
                        if (at & (1 << bit) != 0) == high {
                            set.insert(solve::value(at));
                        }
                    }
                    let outside = set.complement();
                    let cause = self.fact(Fact::Tie);
                    out.push(Incompatibility {
                        terms: vec![
                            Term { var, set },
                            Term {
                                var: package,
                                set: outside,
                            },
                        ],
                        cause,
                    });
                }
            }
        }
    }

    /// The facts of the feature `feature` of package variable `package` at `candidate`: each of its entries, or that it
    /// does not exist.
    fn feature(
        &mut self,
        var: u32,
        package: u32,
        feature: Sym,
        candidate: usize,
        repeated: bool,
        out: &mut Vec<Incompatibility>,
    ) -> Result<(), Diagnostic> {
        let (candidates, index) = self.candidates(package, candidate);
        if self
            .request
            .policy
            .excludes_feature(&self.names.read(), &candidates[index], feature, self.now)
        {
            let cause = self.fact(Fact::FeaturePolicy);
            out.push(Incompatibility {
                terms: vec![Term {
                    var,
                    set: self.matching(var, |c| {
                        self.request
                            .policy
                            .excludes_feature(&self.names.read(), c, feature, self.now)
                    }),
                }],
                cause,
            });
            return Ok(());
        }
        let when = Term {
            var,
            set: self.one(var, candidate),
        };
        let Some(declared) = (candidates[index].features.iter()).find(|declared| declared.name == feature) else {
            let lacks = |candidate: &Candidate| !(candidate.features.iter()).any(|declared| declared.name == feature);
            self.missing(var, lacks, out);
            return Ok(());
        };
        for (entry, &text) in declared.enables.iter().enumerate() {
            let cause = self.fact(Fact::Entry(narrow(entry)));
            // `dep:x` needs the edge `x`. `x?` needs the feature `x` where the edge `x` is on. `f` needs the feature.
            let (target, condition) = match Entry::read(self.names, text).map_err(exceeded)? {
                Entry::Dep(dep) => (Key::Dep(package, dep), None),
                Entry::Implied(dep) => (Key::Feature(package, dep), Some(Key::Dep(package, dep))),
                Entry::Weak(dep, wanted) => {
                    self.weak(&when, package, candidate, dep, wanted, cause, out)?;
                    continue;
                }
                Entry::Feature(name) => (Key::Feature(package, name), None),
            };
            let mut active = when.clone();
            if repeated && condition.is_none() {
                active.set = self.matching(var, |candidate| {
                    let declared = candidate.features.iter().find(|declared| declared.name == feature);
                    declared.and_then(|declared| declared.enables.get(entry)) == Some(&text)
                });
            }
            let outside = active.set.complement();
            let mut terms = Vec::with_capacity(2 + usize::from(condition.is_some()));
            terms.push(active);
            if let Some(condition) = condition {
                let condition = self.var(condition, (0, 0));
                terms.push(Term {
                    var: condition,
                    set: self.one(condition, candidate),
                });
            }
            let target = self.var(target, (0, 0));
            terms.push(Term {
                var: target,
                set: outside,
            });
            out.push(Incompatibility { terms, cause });
        }
        Ok(())
    }

    /// `dep/wanted` requests feature `wanted` on each enabled edge named `dep` of package variable `package` at
    /// `candidate`. Non-optional edges always apply. Optional edges require their dependency variable.
    #[expect(clippy::too_many_arguments, reason = "one entry of one feature")]
    fn weak(
        &mut self,
        when: &Term,
        package: u32,
        candidate: usize,
        dep: Sym,
        wanted: Sym,
        cause: Cause,
        out: &mut Vec<Incompatibility>,
    ) -> Result<(), Diagnostic> {
        let (candidates, index) = self.candidates(package, candidate);
        for edge in (candidates[index].deps.iter()).filter(|edge| edge.name == dep && edge.class != DepClass::Test) {
            let Some(want) = Want::of(edge, std::slice::from_ref(&wanted), false) else {
                continue;
            };
            let mut terms = vec![when.clone()];
            if edge.spec().optional {
                let var = self.var(Key::Dep(package, dep), (0, 0));
                terms.push(Term {
                    var,
                    set: self.one(var, candidate),
                });
            }
            self.conditional(
                candidate,
                Conditional {
                    when: terms,
                    from: package,
                    want: Want::new(want),
                    cause,
                },
                out,
            )?;
        }
        Ok(())
    }

    /// Emits a conditional feature request after its dependency facts expand. A nonoptional edge needs no wait.
    fn conditional(
        &mut self,
        candidate: usize,
        request: Conditional,
        out: &mut Vec<Incompatibility>,
    ) -> Result<(), Diagnostic> {
        if let Some(dependency) = request.when.get(1) {
            let state = self
                .conditional
                .entry((dependency.var, narrow(candidate)))
                .or_insert_with(|| ConditionalState::Waiting(Vec::new()));
            if let ConditionalState::Waiting(requests) = state {
                requests.push(request);
                return Ok(());
            }
        }
        self.want(&request.when, request.from, request.want.written(), request.cause, out)
            .map(drop)
    }
}
