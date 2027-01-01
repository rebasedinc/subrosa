//! The validator: the rules of a resolution, stated over the records of the index, the
//! request, and its policy. It checks each answer of the solver, also in user runs, and only it makes a [`Solution`].
//! It never reads the encoding, so a defect of the encoding cannot pass both.
//!
//! The solver states each answer over subjects: what each of its variables stands for, in the identities of the
//! records. A value of a subject is an index into a list that the validator makes itself. For a package or its
//! feature, `default`, or optional dependency, the list holds filtered bucket versions. Orders versions oldest first.
//! For a choice, it holds the buckets of its package with a kept version that its requirement matches, in order.
//! Absent is the index after the last.
//!
//! The rules:
//!
//! 1. The root is present.
//! 2. Each requirement, and each edge of a present version that applies, binds a version of its package that it
//!    matches. Where one bucket holds a match, it binds that bucket. Else its choice is present and names the bucket.
//!    Its features hold at that version, and so does `default` when it asks for it.
//! 3. A feature, `default`, or optional dependency at a version holds its package at that version.
//! 4. `default` at a version turns on the feature `default` where the version declares it.
//! 5. A feature at a version is declared there and enables each entry. `f` enables feature `f`.
//!    `dep:x` enables optional dependency `x`. `x/f` enables feature `f` on each applicable edge `x`.
//!    `x?` enables feature `x` where optional dependency `x` is enabled.
//! 6. An optional dependency at a version names an optional edge of that version, which then applies.
//! 7. No two packages share a `links` value, and no package has the `links` value of a member.
//! 8. No two buckets of one name that the duplicate policy forbids are present together.
//! 9. A requirement or an edge binds the newest version, among those that the requirements of its member or the edges
//!    of its version bind, that it accepts: it matches the version, which declares each feature that it asks
//!    ([`asked`]). The lock records the binding of an entry that accepts no newer version that it matches, and derives
//!    each other one by this rule.
//! 10. Two requirements for the same package and source that apply together ([`together`]) bind one version. One crate links
//!     both under one name. Two that only a test crate links together ([`tested`]) and that match no common bucket bind
//!     a package each, as in Cargo: each other crate of the member builds, and the plan refuses that test crate (SR4029).
//!
//! 11. The selected versions and bindings cannot repeat a cycle that this plan already found.
//!
//! A dev edge never applies. An edge to a package of the workspace binds nothing here.

use std::sync::Arc;

use super::{
    Candidate, Conflict, Exclusion, Index, Prefer, Requirement, ResolveRequest, Stop,
    encode::Fact,
    narrow,
    solve::{Cause, Incompatibility, Set, Term, Value},
};
use crate::{
    diagnostic::Diagnostic,
    engine::exceeded,
    format::semver::{Bucket, Version, VersionReq},
    model::{Id, Interner, Names, Sym, hash::FastMap},
    project::{Dep, DepClass, Entry, Patch, Source, Target},
};

/// A package of a solution: one bucket of one name from one source.
pub(super) type Package = (Source, Sym, Bucket);

/// Where a version is: the versions of its file, which the index shares, and its index there.
type Place = (Arc<[Candidate]>, usize);

/// A run of a list: its start and its end.
type Run = (usize, usize);

/// What a variable of the solver stands for, in the identities of the records.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Subject {
    /// The root of the request.
    Root,
    /// The version of a package.
    Package(Package),
    /// A feature of a package, at the version of the package where it is on.
    Feature(Package, Sym),
    /// `default` of a package, at the version where an edge asks for it.
    Default(Package),
    /// An optional dependency of a package, by the name that the code uses, at the version where it is on.
    Dep(Package, Sym),
    /// A bucket choice for a requirement or edge matching multiple buckets. Holds the dependent package (`None` for
    /// root) and the target package's source, name, and requirement.
    Choice(Option<Package>, Source, Sym, Option<VersionReq>),
}

/// A solution that the validator accepted. Only the validator makes its records and bindings, so no caller removes one.
///
/// ```compile_fail,E0616
/// use subrosa::resolve::Solution;
/// fn remove_records(solution: &mut Solution) {
///     solution.records.clear();
/// }
/// ```
///
/// ```compile_fail,E0616
/// use subrosa::resolve::Solution;
/// fn remove_requirements(solution: &mut Solution) {
///     solution.requirements.clear();
/// }
/// ```
#[derive(Clone, Debug)]
pub struct Solution {
    /// One validated edge for each replacement. A candidate alone proves nothing.
    pub(super) patches: Vec<(String, String)>,
    /// Why a matching edge stayed on its original source. Only unused entries need this evidence.
    pub(super) rejected: FastMap<String, String>,
    /// Each version that it holds, sorted by name, version, and source.
    records: Vec<Record>,
    /// The record that each requirement binds, or none when it binds a member.
    requirements: Vec<Option<u32>>,
}

/// One version of a solution. No caller removes its edge bindings.
///
/// ```compile_fail,E0616
/// use subrosa::resolve::Record;
/// fn remove_edges(record: &mut Record) {
///     record.edges.clear();
/// }
/// ```
#[derive(Clone)]
pub struct Record {
    /// The versions of its file, shared with the index, and the index of this version there.
    version: Place,
    /// Bindings for applicable version edges. Each gives the edge index in [`Candidate::deps`] and the bound record
    /// index.
    edges: Vec<(u32, u32)>,
    /// The name of each member that an applicable edge binds: by a root `[patch]`, or as a member. No record holds it.
    members: Vec<Sym>,
}

impl Solution {
    /// Each version, sorted by name, version, and source.
    #[must_use]
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    /// The record index that each requirement binds, or none for a member.
    #[must_use]
    pub fn requirements(&self) -> &[Option<u32>] {
        &self.requirements
    }
}

impl Record {
    /// Each applicable edge index and the record index that it binds.
    #[must_use]
    pub fn edges(&self) -> &[(u32, u32)] {
        &self.edges
    }

    /// The name of each member that an applicable edge binds, in order, once.
    #[must_use]
    pub fn members(&self) -> &[Sym] {
        &self.members
    }

    /// The version.
    #[must_use]
    pub fn candidate(&self) -> &Candidate {
        &self.version.0[self.version.1]
    }

    /// Each version of its package, as its index file lists them.
    #[must_use]
    pub fn versions(&self) -> &[Candidate] {
        &self.version.0
    }
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record")
            .field("candidate", self.candidate())
            .field("edges", &self.edges)
            .finish()
    }
}

/// The versions of one package that the validator read.
pub(super) struct File {
    pub(super) candidates: Arc<[Candidate]>,
    /// The candidates that the filters keep, as indices, oldest first.
    kept: Vec<usize>,
    /// Each candidate that a filter removed, which an explanation names.
    pub(super) excluded: Vec<Exclusion>,
    /// Each bucket of the kept candidates, in order, and its run of `kept`.
    runs: Vec<(Bucket, Run)>,
    /// Buckets with retained versions matching each requirement, cached on first use as a run of
    /// [`Validator::chosen`]. Includes unrestricted and requirement-specific sets.
    buckets: (Option<Run>, FastMap<VersionReq, Run>),
}

/// The validator of the answers to one request.
pub(super) struct Validator<'a, I> {
    request: &'a ResolveRequest,
    names: &'a Names,
    index: I,
    now: i64,
    prefer: &'a Prefer,
    files: FastMap<(Source, Sym), File>,
    /// The buckets that the requirements of each file match, in runs.
    chosen: Vec<Bucket>,
}

/// SR9001: the answer of the solver breaks the rule that `detail` names.
fn broken(detail: &str) -> Stop {
    let message = format!("internal error: the answer of the solver breaks a rule: {detail}");
    Stop::Failed(Diagnostic::error("SR9001", message))
}

/// The member of a set for value `index`.
pub(super) fn value(index: usize) -> Id<Value> {
    Id::from_index(index).expect("a value fits in u32")
}

/// Whether `set` holds absent.
pub(super) fn absent(set: &Set) -> bool {
    set.contains(value(set.domain() - 1))
}

/// Each value of `set` but absent.
pub(super) fn values(set: &Set) -> impl Iterator<Item = usize> + '_ {
    let size = set.domain() - 1;
    set.iter().map(Id::index).filter(move |&index| index < size)
}

/// The value of `set` when it holds one value and not absent.
fn only(set: &Set) -> Option<usize> {
    let mut each = values(set);
    let first = each.next()?;
    (each.next().is_none() && !absent(set)).then_some(first)
}

/// What an edge or a requirement wants of its package: the source, the name, the requirement, the features, and
/// `default`.
pub(super) type Want<'d> = (&'d Source, Sym, Option<&'d VersionReq>, &'d [Sym], bool);

/// What `dep` wants, or `None` for an edge inside the workspace.
pub(super) fn want(dep: &Dep) -> Option<Want<'_>> {
    let Target::External(written) = &dep.target else {
        return None;
    };
    let spec = dep.spec();
    Some((
        &written.source,
        written.name,
        written.version.as_ref(),
        &spec.features,
        spec.default_features,
    ))
}

/// Whether the requirements `a` and `b` apply together (rule 10): of one member, under one name, linked by one crate, and
/// certainly on one target. Each holds on a declared target that the other holds on. Else each applies on each target,
/// as in an open set or the host role, with one condition. Two conditions that differ in an open set can hold on no one
/// target, so the plan checks them on its target (SR4029).
pub(super) fn together(a: &Requirement, b: &Requirement) -> bool {
    let (x, y) = (&a.dep, &b.dep);
    // A build script links its build dependencies alone. A test crate links the others of each table.
    let linked = (x.class == DepClass::Build) == (y.class == DepClass::Build);
    let scoped = x.krate.is_none() || y.krate.is_none() || x.krate == y.krate;
    a.member == b.member
        && x.name == y.name
        && linked
        && scoped
        && match (&a.targets, &b.targets) {
            (Some(x), Some(y)) => x.iter().any(|target| y.contains(target)),
            (None, None) => x.spec().condition() == y.spec().condition(),
            _ => false,
        }
}

/// Whether only a test crate links both `a` and `b`, which apply together: one of them is of a test table. Each crate
/// that the package builds links the other alone, or neither.
pub(super) fn tested(a: &Requirement, b: &Requirement) -> bool {
    a.dep.class == DepClass::Test || b.dep.class == DepClass::Test
}

/// Whether `dep` applies at each version that has it: an edge to another package, of no dev table and not optional. An
/// edge to a member is one too, and binds no record.
fn applies(dep: &Dep) -> bool {
    dep.class != DepClass::Test && !dep.spec().optional && !matches!(dep.target, Target::Crate(_))
}

/// Whether `dep` is the optional edge `name`, which applies where the optional dependency `name` is on. An edge to a
/// member is one too, and binds no record.
fn optional(dep: &Dep, name: Sym) -> bool {
    dep.name == name && dep.class != DepClass::Test && dep.spec().optional
}

/// The features that `dep` asks of the version that it binds, at the version `at` of its dependent, `None` for a
/// requirement: its own, and each `f` of an entry `x/f` of a feature of `at`, where `x` is its name. A feature that no
/// version declares has no name yet, and its entry fails on its own (`Missing`).
pub(super) fn asked(names: &Interner, dep: &Dep, at: Option<&Candidate>) -> Vec<Sym> {
    let mut asked = dep.spec().features.clone();
    let name = names.text(dep.name);
    for &entry in at
        .into_iter()
        .flat_map(|at| &at.features)
        .flat_map(|feature| &feature.enables)
    {
        if let Entry::Weak(of, wanted) = Entry::parse(names.text(entry))
            && of == name
            && let Some(wanted) = names.get(wanted.as_bytes())
        {
            asked.push(wanted);
        }
    }
    asked.sort_unstable();
    asked.dedup();
    asked
}

/// Whether `candidate` declares each feature of `asked`.
pub(super) fn accepts(candidate: &Candidate, asked: &[Sym]) -> bool {
    asked.iter().all(|&feature| declares(candidate, feature))
}

fn declares(candidate: &Candidate, feature: Sym) -> bool {
    (candidate.features.iter()).any(|declared| declared.name == feature)
}

impl<'a, I: Index> Validator<'a, I> {
    pub(super) fn new(request: &'a ResolveRequest, names: &'a Names, index: I, now: i64, prefer: &'a Prefer) -> Self {
        Self {
            request,
            names,
            index,
            now,
            prefer,
            files: FastMap::default(),
            chosen: Vec::new(),
        }
    }

    /// The source after root `[patch]` for an edge on `name` from `source` with `requirement`. The
    /// named patch package's versions determine it.
    pub(super) fn target(
        &mut self,
        (source, name, requirement): (&Source, Sym, Option<&VersionReq>),
    ) -> Result<Source, Stop> {
        let patch = self.request.patch(&self.names.read(), source, name);
        self.selected((source, name, requirement), patch)
    }

    /// Compare the kept versions independently of the solver's bucket lists.
    fn selected(
        &mut self,
        (source, name, requirement): (&Source, Sym, Option<&VersionReq>),
        patch: Option<&Patch>,
    ) -> Result<Source, Stop> {
        let request = self.request;
        let original = request.indexed(source);
        let Some(patch) = patch else {
            return Ok(original.clone());
        };
        let prefer = self.prefer;
        let selected = if let Some(member) = request.patch_member(patch) {
            member.name == name && patch.accepts(requirement, member.version.as_ref())
        } else {
            let file = self.file(&patch.source, name)?;
            let candidate = file
                .kept
                .iter()
                .rev()
                .map(|&at| &file.candidates[at].version)
                .find(|version| patch.accepts(requirement, Some(version)));
            let Some(version) = candidate else {
                return Ok(original.clone());
            };
            match patch.preferred(prefer, (original, name, requirement), version) {
                Some(wins) => wins,
                None => {
                    let version = version.clone();
                    let registry = self.file(original, name)?;
                    !registry
                        .kept
                        .iter()
                        .rev()
                        .map(|&at| &registry.candidates[at].version)
                        .take_while(|published| **published > version)
                        .any(|published| prefer.takes((original, name), requirement, published))
                }
            }
        };
        Ok(if selected { &patch.source } else { original }.clone())
    }

    /// The versions of `name` from `source`, read once.
    pub(super) fn file(&mut self, source: &Source, name: Sym) -> Result<&File, Stop> {
        let slot = match self.files.entry((source.clone(), name)) {
            std::collections::hash_map::Entry::Occupied(held) => return Ok(held.into_mut()),
            std::collections::hash_map::Entry::Vacant(slot) => slot,
        };
        let candidates = Arc::clone(self.index.versions(source, name)?.candidates());
        let filtered = (self.request).filter(&self.names.read(), &candidates, self.now, self.prefer)?;
        let mut kept = Vec::with_capacity(candidates.len());
        kept.extend((0..candidates.len()).filter(|&index| filtered.kept[index]));
        // The validator orders the versions itself, so a record out of order cannot pass both.
        let order = |a: &usize, b: &usize| candidates[*a].version.cmp(&candidates[*b].version);
        if !kept.is_sorted_by(|a, b| order(a, b).is_le()) {
            kept.sort_by(order);
        }
        // Buckets order as their versions do, so each one is a run of the kept versions.
        let mut runs: Vec<(Bucket, Run)> = Vec::new();
        for (at, &index) in kept.iter().enumerate() {
            let bucket = candidates[index].version.compat_bucket();
            match runs.last_mut() {
                Some((last, (_, end))) if *last == bucket => *end = at + 1,
                _ => runs.push((bucket, (at, at + 1))),
            }
        }
        let buckets = (None, FastMap::default());
        Ok(slot.insert(File {
            candidates,
            kept,
            excluded: filtered.excluded,
            runs,
            buckets,
        }))
    }

    /// The kept versions of `package`, oldest first, as indices into its file: the values of its subjects.
    pub(super) fn versions(&mut self, (source, name, bucket): &Package) -> Result<(Arc<[Candidate]>, &[usize]), Stop> {
        let file = self.file(source, *name)?;
        let run = file.runs.binary_search_by_key(bucket, |&(held, _)| held);
        let (start, end) = run.map_or((0, 0), |at| file.runs[at].1);
        let versions = &file.kept[start..end];
        Ok((Arc::clone(&file.candidates), versions))
    }

    /// The versions of the file of `package`, and the index there of its version at value `at`.
    fn at(&mut self, package: &Package, at: usize) -> Result<Option<Place>, Stop> {
        let (candidates, versions) = self.versions(package)?;
        Ok(versions.get(at).copied().map(|index| (candidates, index)))
    }

    /// The buckets of `name` from `source` with a kept version that `requirement` matches, in order: the values of a
    /// choice. Made once for each requirement.
    pub(super) fn buckets(
        &mut self,
        source: &Source,
        name: Sym,
        requirement: Option<&VersionReq>,
    ) -> Result<&[Bucket], Stop> {
        self.file(source, name)?;
        let prefer = self.prefer;
        let file = (self.files.get_mut(&(source.clone(), name))).expect("a file that the validator read");
        let found = match requirement {
            Some(wanted) => file.buckets.1.get(wanted),
            None => file.buckets.0.as_ref(),
        };
        let (start, end) = match found {
            Some(&run) => run,
            None => {
                let start = self.chosen.len();
                for &(bucket, (first, end)) in &file.runs {
                    let matched =
                        |&index: &usize| prefer.takes((source, name), requirement, &file.candidates[index].version);
                    if file.kept[first..end].iter().any(matched) {
                        self.chosen.push(bucket);
                    }
                }
                let run = (start, self.chosen.len());
                match requirement {
                    Some(wanted) => file.buckets.1.insert(wanted.clone(), run),
                    None => file.buckets.0.replace(run),
                };
                run
            }
        };
        Ok(&self.chosen[start..end])
    }

    /// The number of values of `subject` before absent.
    fn size(&mut self, subject: &Subject) -> Result<usize, Stop> {
        Ok(match subject {
            Subject::Root => 1,
            Subject::Package(package)
            | Subject::Feature(package, _)
            | Subject::Default(package)
            | Subject::Dep(package, _) => self.versions(package)?.1.len(),
            Subject::Choice(_, source, name, requirement) => self.buckets(source, *name, requirement.as_ref())?.len(),
        })
    }

    /// Checks the package and choice decisions against each rule and makes the accepted [`Solution`].
    ///
    /// # Errors
    ///
    /// SR9001 when the solution breaks a rule, or the failure of the index.
    pub(super) fn solution(mut self, decided: &[(Subject, u32)]) -> Result<Solution, Stop> {
        for cycle in &*self.prefer.cycles {
            if let Some(conditions) = self.cycle(cycle)?
                && conditions.iter().all(|term| decided.contains(term))
            {
                return Err(broken("a solution repeats an active unit cycle"));
            }
        }
        let packages = (decided.iter()).filter(|(subject, _)| matches!(subject, Subject::Package(_)));
        let mut held = Vec::with_capacity(packages.count());
        let mut choices = FastMap::default();
        for (subject, at) in decided {
            match subject {
                Subject::Package(package) => {
                    let (candidates, versions) = self.versions(package)?;
                    let index = *(versions.get(*at as usize)).ok_or_else(|| broken("a value of no version"))?;
                    held.push(Held::new(package.clone(), (candidates, index)));
                }
                Subject::Choice(_, source, name, requirement) => {
                    let buckets = self.buckets(source, *name, requirement.as_ref())?;
                    let bucket = *(buckets.get(*at as usize)).ok_or_else(|| broken("a choice of no bucket"))?;
                    choices.insert(subject.clone(), bucket);
                }
                Subject::Root | Subject::Feature(..) | Subject::Default(..) | Subject::Dep(..) => {}
            }
        }
        let names = self.names.read();
        // Two records with one key are one bucket twice, which the check below rejects, so no order of them matters.
        held.sort_unstable_by(|a, b| {
            let (x, y) = (a.candidate(), b.candidate());
            (names.text(x.name), &x.version, &a.package.0).cmp(&(names.text(y.name), &y.version, &b.package.0))
        });
        drop(names);
        let mut by_package = FastMap::with_capacity_and_hasher(held.len(), Default::default());
        for (at, record) in held.iter().enumerate() {
            if by_package.insert(record.package.clone(), at).is_some() {
                return Err(broken("two versions of one bucket"));
            }
        }
        let mut check = Check {
            patches: FastMap::default(),
            rejected: FastMap::default(),
            default: self.names.intern("default").map_err(exceeded)?,
            validator: self,
            held,
            by_package,
            choices,
            work: Vec::new(),
        };
        let request = check.validator.request;
        let mut requirements = Vec::with_capacity(request.requirements.len());
        for requirement in &request.requirements {
            let spec = requirement.dep.spec();
            requirements.push(check.bind(
                (None, request.roots[requirement.member as usize].name),
                &requirement.dep,
                &spec.features,
                spec.default_features,
            )?);
        }
        check.settle()?;
        check.finish(&requirements)
    }

    /// Derives the exact decisions of a failed plan from the filtered index. A version that
    /// has left the index cannot form the same cycle.
    fn cycle(&mut self, cycle: &super::Cycle) -> Result<Option<Vec<(Subject, u32)>>, Stop> {
        let mut decisions = Vec::with_capacity(cycle.versions.len());
        for (package, version) in &cycle.versions {
            let (candidates, versions) = self.versions(package)?;
            let Some(index) = versions.iter().position(|&at| candidates[at].version == *version) else {
                return Ok(None);
            };
            decisions.push((Subject::Package(package.clone()), narrow(index)));
        }
        for ((parent, source, name, requirement), selected) in &cycle.bindings {
            let buckets = self.buckets(source, *name, requirement.as_ref())?;
            let Some(index) = buckets.iter().position(|bucket| bucket == selected) else {
                return Ok(None);
            };
            if buckets.len() > 1 {
                let choice = Subject::Choice(parent.clone(), source.clone(), *name, requirement.clone());
                decisions.push((choice, narrow(index)));
            }
        }
        Ok(Some(decisions))
    }

    /// Checks each step of `conflict`'s derivation tree. The final incompatibility must always hold. Each fact must
    /// follow its named rule. Each derived incompatibility must follow its two causes by one resolution step.
    ///
    /// # Errors
    ///
    /// SR9001 when a step does not hold, or the failure of the index.
    pub(super) fn conflict(mut self, conflict: &Conflict) -> Result<(), Stop> {
        let tree = tree(conflict).ok_or_else(|| broken("a cause of the tree is missing or comes after its result"))?;
        let mut sizes: Vec<Option<usize>> = vec![None; conflict.subjects.len()];
        for &at in &tree {
            let terms = &conflict.incompatibilities[at as usize].terms;
            for (position, term) in terms.iter().enumerate() {
                let subject =
                    (conflict.subjects.get(term.var as usize)).ok_or_else(|| broken("a term of no subject"))?;
                let size = match sizes[term.var as usize] {
                    Some(size) => size,
                    None => *sizes[term.var as usize].insert(self.size(subject)?),
                };
                if term.set.domain() != size + 1 || terms[..position].iter().any(|other| other.var == term.var) {
                    return Err(broken("a term that does not fit its subject"));
                }
            }
        }
        let fails = (conflict.incompatibilities[conflict.root as usize].terms.iter())
            .all(|term| conflict.subjects[term.var as usize] == Subject::Root && !absent(&term.set));
        if !fails {
            return Err(broken("the tree ends in an incompatibility that can hold"));
        }
        for &at in &tree {
            let incompatibility = &conflict.incompatibilities[at as usize];
            let holds = match incompatibility.cause {
                Cause::Derived(left, right) => resolves(
                    &conflict.incompatibilities[left as usize],
                    &conflict.incompatibilities[right as usize],
                    incompatibility,
                ),
                Cause::Fact(fact) => match conflict.facts.get(fact as usize) {
                    Some(fact) => self.holds(&conflict.subjects, fact, &incompatibility.terms)?,
                    None => false,
                },
            };
            if !holds {
                let detail = format!("incompatibility {at} does not follow from {:?}", incompatibility.cause);
                return Err(broken(&detail));
            }
        }
        Ok(())
    }

    /// Whether `terms` follow from `fact`: each assignment where each term holds breaks the rule of the fact.
    fn holds(&mut self, subjects: &[Subject], fact: &Fact, terms: &[Term]) -> Result<bool, Stop> {
        let of = |term: &Term| &subjects[term.var as usize];
        let request = self.request;
        Ok(match (fact, terms) {
            (Fact::Root, [root]) => *of(root) == Subject::Root && values(&root.set).next().is_none(),
            (Fact::Requirement(index), [root, rest @ ..]) => match request.requirements.get(*index as usize) {
                Some(requirement) if *of(root) == Subject::Root && !absent(&root.set) => self.wants(
                    subjects,
                    (None, request.roots[requirement.member as usize].name),
                    &requirement.dep,
                    rest,
                )?,
                _ => false,
            },
            (Fact::Edge(version, edge), [first, rest @ ..]) => {
                self.shared(subjects, of(first), (version, *edge), &first.set, rest)?
            }
            (Fact::Tie, [first, second]) => match of(first) {
                Subject::Feature(package, _) | Subject::Default(package) | Subject::Dep(package, _) => {
                    *of(second) == Subject::Package(package.clone())
                        && !absent(&first.set)
                        && values(&first.set).all(|at| !second.set.contains(value(at)))
                }
                _ => false,
            },
            (Fact::Default, [first, second]) => match of(first) {
                Subject::Default(package) => {
                    let default = self.names.intern("default").map_err(exceeded)?;
                    *of(second) == Subject::Feature(package.clone(), default)
                        && values(&first.set).all(|at| !second.set.contains(value(at)))
                        && self.lacking(package, &first.set, |candidate| declares(candidate, default))?
                }
                _ => false,
            },
            (Fact::FeaturePolicy, [term]) => {
                let (names, now) = (self.names, self.now);
                matches!(of(term), Subject::Feature(package, feature)
                    if self.lacking(package, &term.set, |c| request.policy.excludes_feature(&names.read(), c, *feature, now))?)
            }
            (Fact::Missing, [first]) => match of(first) {
                Subject::Feature(package, feature) => {
                    self.lacking(package, &first.set, |candidate| !declares(candidate, *feature))?
                }
                Subject::Dep(package, name) => self.lacking(package, &first.set, |candidate| {
                    !candidate.deps.iter().any(|dep| optional(dep, *name))
                })?,
                _ => false,
            },
            (Fact::Entry(entry), [first, rest @ ..]) => match of(first) {
                Subject::Feature(package, feature) if !absent(&first.set) => {
                    let mut holds = true;
                    for at in values(&first.set) {
                        holds &= self.entry(subjects, package, (at, *feature, *entry), rest)?;
                    }
                    holds
                }
                _ => false,
            },
            (Fact::Links(links), [one]) => match of(one) {
                Subject::Package(package) => {
                    self.linking(package, *links, &one.set)?
                        && (request.roots.iter()).any(|member| member.links == Some(*links))
                }
                _ => false,
            },
            (Fact::Links(links), [first, second]) => match (of(first), of(second)) {
                (Subject::Package(left), Subject::Package(right)) => {
                    left != right
                        && self.linking(left, *links, &first.set)?
                        && self.linking(right, *links, &second.set)?
                }
                _ => false,
            },
            (Fact::Cycle(index), _) => {
                let Some(cycle) = self.prefer.cycles.get(*index as usize) else {
                    return Ok(false);
                };
                self.cycle(cycle)?.is_some_and(|expected| {
                    expected.len() == terms.len()
                        && terms.iter().zip(expected).all(|(term, (subject, index))| {
                            *of(term) == subject && only(&term.set) == Some(index as usize)
                        })
                })
            }
            (Fact::Newest(facts), _) => self.newest(subjects, facts, terms)?,
            (Fact::Together(first, second), _) => self.together(subjects, (*first, *second), terms)?,
            (Fact::Duplicate(name), [first, second]) => match (of(first), of(second)) {
                (Subject::Package(left), Subject::Package(right)) => {
                    left != right
                        && left.1 == *name
                        && right.1 == *name
                        && !absent(&first.set)
                        && !absent(&second.set)
                        && request.forbids(&self.names.read(), *name, left.2, right.2, self.now)
                }
                _ => false,
            },
            _ => false,
        })
    }

    /// Whether `rest` follows from rule 2 for `dep`, a requirement (`dependent` is `None`) or an edge of a version of
    /// `dependent`.
    fn wants(
        &mut self,
        subjects: &[Subject],
        dependent: (Option<&Package>, Sym),
        dep: &Dep,
        rest: &[Term],
    ) -> Result<bool, Stop> {
        match want(dep) {
            Some(wanted) => self.binds(subjects, dependent, wanted, rest),
            None => Ok(false),
        }
    }

    /// Whether `rest` follows from rule 2 for `wanted`. Every assignment satisfying all `rest` terms must lack a
    /// matching version with the required features and `default`.
    fn binds(
        &mut self,
        subjects: &[Subject],
        (dependent, parent): (Option<&Package>, Sym),
        (source, name, requirement, features, default): Want<'_>,
        rest: &[Term],
    ) -> Result<bool, Stop> {
        let of = |term: &Term| &subjects[term.var as usize];
        let patch = self.request.patch(&self.names.read(), source, name);
        let source = self.selected((source, name, requirement), patch)?;
        let limit = patch
            .filter(|patch| patch.source == source)
            .and_then(|patch| patch.version.as_ref());
        let buckets = self.buckets(&source, name, requirement)?;
        let choice = Subject::Choice(dependent.cloned(), source.clone(), name, requirement.cloned());
        let (bucket, target) = match (buckets, rest) {
            ([], []) => return Ok(true),
            ([bucket], []) => (*bucket, None),
            ([bucket], [target]) => (*bucket, Some(target)),
            ([_, _, ..], [chosen, tail @ ..]) if *of(chosen) == choice => {
                if tail.is_empty() && values(&chosen.set).next().is_none() {
                    return Ok(true);
                }
                let Some(bucket) = only(&chosen.set).and_then(|at| buckets.get(at)) else {
                    return Ok(false);
                };
                match tail {
                    [] => (*bucket, None),
                    [target] => (*bucket, Some(target)),
                    _ => return Ok(false),
                }
            }
            _ => return Ok(false),
        };
        let package = (source, name, bucket);
        let fits = target.is_none_or(|target| match of(target) {
            Subject::Package(other) => *other == package,
            Subject::Default(other) => *other == package && default,
            Subject::Feature(other, feature) => *other == package && features.contains(feature),
            _ => false,
        });
        let prefer = self.prefer;
        let policy = &self.request.policy;
        let now = self.now;
        let (candidates, versions) = self.versions(&package)?;
        let outside = (versions.iter().enumerate()).all(|(at, &index)| {
            target.is_some_and(|target| !target.set.contains(value(at)))
                || !prefer.takes((&package.0, name), requirement, &candidates[index].version)
                || limit.is_some_and(|wanted| !wanted.matches(&candidates[index].version))
                || policy.edge_bans(parent, name, now).any(|r| {
                    r.version
                        .as_ref()
                        .is_none_or(|req| req.matches(&candidates[index].version))
                })
        });
        Ok(fits && outside)
    }

    /// Whether each version in `set` has an equal edge under the activation of `subject`, and `rest` follows from it.
    fn shared(
        &mut self,
        subjects: &[Subject],
        subject: &Subject,
        at: (&Version, u32),
        set: &Set,
        rest: &[Term],
    ) -> Result<bool, Stop> {
        match (subject, self.edge(subject, at, set)?) {
            (Subject::Package(package) | Subject::Dep(package, _), Some((candidates, index))) => self.wants(
                subjects,
                (Some(package), package.1),
                &candidates[index].deps[at.1 as usize],
                rest,
            ),
            _ => Ok(false),
        }
    }

    /// The versions of the package of `subject` and the index there of `version`, when its edge `edge` is on under
    /// `subject` and each version in `set` has an equal one.
    fn edge(&mut self, subject: &Subject, (version, edge): (&Version, u32), set: &Set) -> Result<Option<Place>, Stop> {
        let (package, name) = match subject {
            Subject::Package(package) => (package, None),
            Subject::Dep(package, name) => (package, Some(*name)),
            _ => return Ok(None),
        };
        let active = |dep: &Dep| name.map_or_else(|| applies(dep), |name| optional(dep, name));
        let (candidates, versions) = self.versions(package)?;
        let named = (versions.iter().copied()).find(|&index| candidates[index].version == *version);
        let Some((index, dep)) = named.and_then(|index| Some((index, candidates[index].deps.get(edge as usize)?)))
        else {
            return Ok(None);
        };
        let each = values(set).all(|at| {
            (versions.get(at)).is_some_and(|&index| {
                (candidates[index].deps.iter()).any(|other| active(other) && want(other) == want(dep))
            })
        });
        Ok((active(dep) && each && !absent(set)).then_some((candidates, index)))
    }

    /// The requirement or the edge of `fact`, with the term of `terms` that turns it on.
    fn stated(&mut self, subjects: &[Subject], fact: &Fact, terms: &[Term]) -> Result<Option<Stated>, Stop> {
        match fact {
            Fact::Requirement(index) => {
                let on =
                    (terms.iter()).position(|term| subjects[term.var as usize] == Subject::Root && !absent(&term.set));
                let requirement = self.request.requirements.get(*index as usize);
                Ok((requirement.zip(on))
                    .map(|(requirement, on)| (None, requirement.member, requirement.dep.clone(), on)))
            }
            Fact::Edge(version, edge) => {
                for (on, term) in terms.iter().enumerate() {
                    let subject = &subjects[term.var as usize];
                    if let Subject::Package(package) | Subject::Dep(package, _) = subject
                        && let Some((candidates, index)) = self.edge(subject, (version, *edge), &term.set)?
                    {
                        let dep = candidates[index].deps[*edge as usize].clone();
                        return Ok(Some((Some(package.clone()), 0, dep, on)));
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// Whether rule 10 binds the requirements `a` and `b` to one version: they are for one package of one source and
    /// apply together, and a crate that the package builds links both, or they match a common bucket.
    fn unites(&mut self, a: &Requirement, b: &Requirement) -> Result<bool, Stop> {
        let (Some((source, name, x, ..)), Some((other, named, y, ..))) = (want(&a.dep), want(&b.dep)) else {
            return Ok(false);
        };
        if name != named || !together(a, b) {
            return Ok(false);
        }
        let source = self.target((source, name, x))?;
        if source != self.target((other, named, y))? {
            return Ok(false);
        }
        if !tested(a, b) {
            return Ok(true);
        }
        let xs = self.buckets(&source, name, x)?.to_vec();
        Ok(self.buckets(&source, name, y)?.iter().any(|bucket| xs.contains(bucket)))
    }

    /// Whether `terms` follow from rule 10 for the requirements `first` and `second`, which apply together and differ in
    /// their requirements: the root, and the choice of each one that matches two buckets or more, give them two buckets.
    fn together(&mut self, subjects: &[Subject], (first, second): (u32, u32), terms: &[Term]) -> Result<bool, Stop> {
        let requirements = &self.request.requirements;
        let (Some(a), Some(b)) = (requirements.get(first as usize), requirements.get(second as usize)) else {
            return Ok(false);
        };
        let (Some((source, name, x, ..)), Some((_, _, y, ..))) = (want(&a.dep), want(&b.dep)) else {
            return Ok(false);
        };
        if x == y || !self.unites(a, b)? {
            return Ok(false);
        }
        let source = self.target((source, name, x))?;
        let (xs, ys) = (
            self.buckets(&source, name, x)?.to_vec(),
            self.buckets(&source, name, y)?.to_vec(),
        );
        // The bucket that a requirement takes: its one bucket, else the one value of the term of its choice.
        let mut chosen = 0;
        let mut taken = |buckets: &[Bucket], wanted: Option<&VersionReq>| {
            if let [only] = buckets {
                return Some(*only);
            }
            let choice = Subject::Choice(None, source.clone(), name, wanted.cloned());
            let term = terms.iter().find(|term| subjects[term.var as usize] == choice)?;
            chosen += 1;
            buckets.get(only(&term.set)?).copied()
        };
        let (left, right) = (taken(&xs, x), taken(&ys, y));
        let root = |term: &Term| subjects[term.var as usize] == Subject::Root && !absent(&term.set);
        Ok(left.zip(right).is_some_and(|(left, right)| left != right)
            && terms.iter().filter(|term| root(term)).count() == 1
            && terms.len() == chosen + 1)
    }

    /// Whether `terms` follow from rule 9 for the two edges of `facts`, of one dependent on one package: the first
    /// takes a bucket older than one that the second binds at a version that the first matches.
    fn newest(&mut self, subjects: &[Subject], facts: &[Fact; 2], terms: &[Term]) -> Result<bool, Stop> {
        let of = |term: &Term| &subjects[term.var as usize];
        let (Some((from, member, taker, on)), Some((other, of_member, binder, sibling))) = (
            self.stated(subjects, &facts[0], terms)?,
            self.stated(subjects, &facts[1], terms)?,
        ) else {
            return Ok(false);
        };
        let (Some((source, name, wanted, ..)), Some((to, same, binds, ..))) = (want(&taker), want(&binder)) else {
            return Ok(false);
        };
        let (source, to) = (self.target((source, name, wanted))?, self.target((to, same, binds))?);
        if (&from, member, &source, name) != (&other, of_member, &to, same) {
            return Ok(false);
        }
        // The terms that are left: the choice of the first edge, the newer bucket, and the choice of the second edge.
        let mut rest = (terms.iter().enumerate()).filter(|(at, _)| *at != on && *at != sibling);
        let (Some((_, chosen)), Some((_, newer))) = (rest.next(), rest.next()) else {
            return Ok(false);
        };
        let (taken, more) = (rest.next(), rest.next());
        let Subject::Package(package) = of(newer) else {
            return Ok(false);
        };
        let buckets = self.buckets(&source, name, wanted)?;
        let at = (buckets.iter()).position(|bucket| (&source, name, *bucket) == (&package.0, package.1, package.2));
        let older = at.is_some_and(|at| !absent(&chosen.set) && values(&chosen.set).all(|taken| taken < at));
        let bound = self.buckets(&source, name, binds)?;
        let binding = match (bound, taken) {
            ([only], None) => *only == package.2,
            ([_, _, ..], Some((_, taken))) => {
                *of(taken) == Subject::Choice(from.clone(), source.clone(), name, binds.cloned())
                    && only(&taken.set).is_some_and(|taken| bound.get(taken) == Some(&package.2))
            }
            _ => false,
        };
        let Some(asked) = self.asked(from.as_ref(), &taker, &terms[on])? else {
            return Ok(false);
        };
        let prefer = self.prefer;
        let (candidates, versions) = self.versions(package)?;
        let matched = !absent(&newer.set)
            && values(&newer.set).all(|at| {
                (versions.get(at)).is_some_and(|&index| {
                    prefer.takes((&source, name), wanted, &candidates[index].version)
                        && accepts(&candidates[index], &asked)
                })
            });
        Ok(more.is_none()
            && older
            && binding
            && matched
            && *of(chosen) == Subject::Choice(from, source, name, wanted.cloned()))
    }

    /// The features that `dep` asks at each version of `on`, a term of its dependent `from`, `None` for the root, when
    /// each version asks the same ones ([`asked`]).
    fn asked(&mut self, from: Option<&Package>, dep: &Dep, on: &Term) -> Result<Option<Vec<Sym>>, Stop> {
        let Some(from) = from else {
            return Ok(Some(asked(&self.names.read(), dep, None)));
        };
        let names = self.names;
        let (candidates, versions) = self.versions(from)?;
        let names = names.read();
        let mut each = values(&on.set).map(|at| {
            versions
                .get(at)
                .map(|&index| asked(&names, dep, Some(&candidates[index])))
        });
        let Some(Some(first)) = each.next() else {
            return Ok(None);
        };
        Ok(each.all(|other| other.as_ref() == Some(&first)).then_some(first))
    }

    /// Whether `rest` follows from the entry `entry` of the feature `feature` at value `at` of `package` (rule 5).
    fn entry(
        &mut self,
        subjects: &[Subject],
        package: &Package,
        (at, feature, entry): (usize, Sym, u32),
        rest: &[Term],
    ) -> Result<bool, Stop> {
        let of = |term: &Term| &subjects[term.var as usize];
        let Some((file, index)) = self.at(package, at)? else {
            return Ok(false);
        };
        let candidate = &file[index];
        let declared = (candidate.features.iter()).find(|declared| declared.name == feature);
        let Some(&text) = declared.and_then(|declared| declared.enables.get(entry as usize)) else {
            return Ok(false);
        };
        let off = |term: &Term| !term.set.contains(value(at));
        let on = |term: &Term, dep: Sym| *of(term) == Subject::Dep(package.clone(), dep) && only(&term.set) == Some(at);
        Ok(match (Entry::read(self.names, text).map_err(exceeded)?, rest) {
            (Entry::Feature(name), [target]) => *of(target) == Subject::Feature(package.clone(), name) && off(target),
            (Entry::Dep(dep), [target]) => *of(target) == Subject::Dep(package.clone(), dep) && off(target),
            (Entry::Implied(dep), [condition, target]) => {
                on(condition, dep) && *of(target) == Subject::Feature(package.clone(), dep) && off(target)
            }
            (Entry::Weak(dep, wanted), _) => {
                let mut follows = false;
                for edge in (candidate.deps.iter()).filter(|edge| edge.name == dep && edge.class != DepClass::Test) {
                    let rest = match (edge.spec().optional, rest) {
                        (false, rest) => rest,
                        (true, [condition, rest @ ..]) if on(condition, dep) => rest,
                        (true, _) => continue,
                    };
                    let Some((source, name, requirement, ..)) = want(edge) else {
                        continue;
                    };
                    let wanted = (source, name, requirement, std::slice::from_ref(&wanted), false);
                    if self.binds(subjects, (Some(package), package.1), wanted, rest)? {
                        follows = true;
                        break;
                    }
                }
                follows
            }
            _ => false,
        })
    }

    /// Whether `lacks` holds of each value of `set`, a version of `package`, and absent is not in it.
    fn lacking(&mut self, package: &Package, set: &Set, lacks: impl Fn(&Candidate) -> bool) -> Result<bool, Stop> {
        let (candidates, versions) = self.versions(package)?;
        Ok(!absent(set) && values(set).all(|at| (versions.get(at)).is_some_and(|&index| lacks(&candidates[index]))))
    }

    /// Whether each value of `set` is a version of `package` with the `links` value `links`, and absent is not.
    fn linking(&mut self, package: &Package, links: Sym, set: &Set) -> Result<bool, Stop> {
        let (candidates, versions) = self.versions(package)?;
        Ok(!absent(set)
            && values(set).all(|at| (versions.get(at)).is_some_and(|&index| candidates[index].links == Some(links))))
    }
}

/// Each incompatibility of the derivation tree of `conflict`, once, in order, so each comes after its causes. `None`
/// when a cause is missing, or does not come before its result, so that the tree could hold a cycle.
fn tree(conflict: &Conflict) -> Option<Vec<u32>> {
    let mut seen = vec![false; conflict.incompatibilities.len()];
    let mut pending = vec![conflict.root];
    let mut tree = Vec::new();
    while let Some(at) = pending.pop() {
        if std::mem::replace(seen.get_mut(at as usize)?, true) {
            continue;
        }
        tree.push(at);
        if let Cause::Derived(left, right) = conflict.incompatibilities[at as usize].cause {
            if left >= at || right >= at {
                return None;
            }
            pending.extend([left, right]);
        }
    }
    tree.sort_unstable();
    Some(tree)
}

/// Whether one resolution step derives `derived` from `left` and `right`. Unions their terms on one shared variable
/// and intersects their terms on every other variable. `derived` follows when each term of the result that is not the
/// whole set holds a term of `derived` of its variable.
fn resolves(left: &Incompatibility, right: &Incompatibility, derived: &Incompatibility) -> bool {
    let mut pivots = (left.terms.iter()).filter(|term| right.terms.iter().any(|other| other.var == term.var));
    pivots.any(|pivot| {
        let mut resolvent = left.terms.clone();
        for term in &right.terms {
            match resolvent.iter_mut().find(|other| other.var == term.var) {
                Some(other) if term.var == pivot.var => {
                    other.set.union_with(&term.set);
                }
                Some(other) => {
                    other.set.intersect_with(&term.set);
                }
                None => resolvent.push(term.clone()),
            }
        }
        (resolvent.iter()).all(|term| {
            term.set.is_full()
                || (derived.terms.iter()).any(|other| other.var == term.var && other.set.is_subset(&term.set))
        })
    })
}

/// A requirement or an edge that a fact names: its dependent, its member for a requirement, its entry, and the place of
/// the term that turns it on.
type Stated = (Option<Package>, u32, Dep, usize);

/// A record of a solution while the check runs: its package and version, its edges, and what holds of it so far.
struct Held {
    package: Package,
    /// The file of its package, and the index of its version there.
    version: Place,
    edges: Vec<(u32, u32)>,
    /// The name of each member that an applicable edge binds.
    members: Vec<Sym>,
    /// Whether a requirement or an edge binds it.
    bound: bool,
    /// The features that are on.
    features: Vec<Sym>,
    /// The optional dependencies that are on.
    optional: Vec<Sym>,
}

impl Held {
    fn new(package: Package, version: Place) -> Self {
        Self {
            package,
            version,
            edges: Vec::new(),
            members: Vec::new(),
            bound: false,
            features: Vec::new(),
            optional: Vec::new(),
        }
    }

    fn candidate(&self) -> &Candidate {
        &self.version.0[self.version.1]
    }
}

/// What the check of a solution does next.
enum Work {
    /// The record is bound, so each of its edges that is not optional applies.
    Bound(usize),
    /// A feature is on at the record.
    Feature(usize, Sym),
    /// An optional dependency is on at the record.
    Optional(usize, Sym),
}

/// The check of one solution: the least closure of its requirements under rules 2 to 6, then rules 7 and 8.
struct Check<'a, I> {
    patches: FastMap<String, String>,
    rejected: FastMap<String, String>,
    validator: Validator<'a, I>,
    held: Vec<Held>,
    by_package: FastMap<Package, usize>,
    /// The bucket of each choice that the solver decided.
    choices: FastMap<Subject, Bucket>,
    work: Vec<Work>,
    default: Sym,
}

impl<I: Index> Check<'_, I> {
    /// Binds `dep`, a requirement (`from` is `None`) or an edge of record `from`, with `features` and `default` (rule
    /// 2). Returns the record that it binds: none for an edge to a member, which is a root.
    fn bind(
        &mut self,
        (from, parent): (Option<usize>, Sym),
        dep: &Dep,
        features: &[Sym],
        default: bool,
    ) -> Result<Option<usize>, Stop> {
        let Some((source, name, requirement, ..)) = want(dep) else {
            return match dep.target {
                Target::Member(member) => {
                    if let Some(from) = from {
                        self.held[from].members.push(member);
                    }
                    Ok(None)
                }
                _ => Err(broken("an edge of no package")),
            };
        };
        let request = self.validator.request;
        let patch = if request.patches.is_empty() {
            None
        } else {
            request.patch(&self.validator.names.read(), source, name)
        };
        let member = patch.and_then(|patch| {
            request
                .patch_member(patch)
                .filter(|member| member.name == name && patch.accepts(requirement, member.version.as_ref()))
        });
        let interner = self.validator.names;
        let original = request.indexed(source);
        let mut used = |version: Option<&Version>| {
            let Some(patch) = patch else { return };
            if self.patches.contains_key(patch.key()) {
                return;
            }
            let names = interner.read();
            let parent = names.text(parent);
            let wanted = super::lock::requirement_text(requirement);
            let Source::Registry(registry) = original else {
                return;
            };
            let version = version.map_or_else(|| "member".to_owned(), ToString::to_string);
            let selected = super::lock::source_suffix(&patch.source);
            self.patches.insert(
                patch.key().to_owned(),
                format!(
                    "`{parent}` requires `{} {wanted}` from `{registry}` and selects `{} {version}{selected}`",
                    patch.name, patch.name
                ),
            );
        };
        if let Some(member) = member {
            if let Some(from) = from {
                self.held[from].members.push(member.name);
            }
            used(member.version.as_ref());
            return Ok(None);
        }
        let source = self.validator.selected((source, name, requirement), patch)?;
        let buckets = self.validator.buckets(&source, name, requirement)?;
        let bucket = match buckets[..] {
            [] => return Err(broken("an edge that no kept version matches")),
            [bucket] => bucket,
            _ => {
                let dependent = from.map(|from| self.held[from].package.clone());
                let choice = Subject::Choice(dependent, source.clone(), name, requirement.cloned());
                *(self.choices.get(&choice)).ok_or_else(|| broken("an edge of more than one bucket that takes none"))?
            }
        };
        let record = *(self.by_package.get(&(source, name, bucket)))
            .ok_or_else(|| broken("an edge that binds a bucket that the solution does not hold"))?;
        let held = &mut self.held[record];
        if self
            .validator
            .request
            .policy
            .edge_bans(parent, name, self.validator.now)
            .any(|ban| {
                ban.version
                    .as_ref()
                    .is_none_or(|req| req.matches(&held.candidate().version))
            })
        {
            return Err(broken("a dependency of a package outside its permitted dependents"));
        }
        if !(self.validator.prefer).takes((&held.package.0, name), requirement, &held.candidate().version) {
            return Err(broken("an edge that binds a version that it does not match"));
        }
        if let Some(patch) = patch {
            let selected = &held.candidate().version;
            if patch.source == held.package.0 && (original != &patch.source || patch.version.is_some()) {
                if !patch.accepts(requirement, Some(selected)) {
                    return Err(broken("an edge outside its patch version"));
                }
                used(Some(selected));
            } else if !self.rejected.contains_key(patch.key()) && !self.patches.contains_key(patch.key()) {
                let file = self.validator.files.get(&(patch.source.clone(), name));
                let reason = match file {
                    Some(file)
                        if file
                            .candidates
                            .iter()
                            .all(|v| !patch.accepts(requirement, Some(&v.version))) =>
                    {
                        "the version requirement excludes the replacement"
                    }
                    Some(file)
                        if file
                            .kept
                            .iter()
                            .any(|&at| patch.accepts(requirement, Some(&file.candidates[at].version))) =>
                    {
                        "the locked or newer registry version takes precedence"
                    }
                    _ => "another constraint excludes the replacement",
                };
                let parent = interner.read().text(parent).to_owned();
                let wanted = super::lock::requirement_text(requirement);
                self.rejected.insert(
                    patch.key().to_owned(),
                    format!(
                        "`{parent}` requires `{} {wanted}` and selects `{selected}` – {reason}",
                        patch.name
                    ),
                );
            }
        }
        if !std::mem::replace(&mut held.bound, true) {
            self.work.push(Work::Bound(record));
        }
        self.work
            .extend(features.iter().map(|&feature| Work::Feature(record, feature)));
        if default && declares(held.candidate(), self.default) {
            self.work.push(Work::Feature(record, self.default));
        }
        Ok(Some(record))
    }

    /// Does each work item until none is left.
    fn settle(&mut self) -> Result<(), Stop> {
        while let Some(work) = self.work.pop() {
            match work {
                Work::Bound(record) => {
                    let (candidates, index) = self.held[record].version.clone();
                    for (edge, dep) in (candidates[index].deps.iter().enumerate()).filter(|(_, dep)| applies(dep)) {
                        let spec = dep.spec();
                        if let Some(to) = self.bind(
                            (Some(record), self.held[record].package.1),
                            dep,
                            &spec.features,
                            spec.default_features,
                        )? {
                            self.held[record].edges.push((narrow(edge), narrow(to)));
                        }
                    }
                }
                Work::Feature(record, feature) => self.feature(record, feature)?,
                Work::Optional(record, name) => self.optional(record, name)?,
            }
        }
        Ok(())
    }

    /// Turns on the feature `feature` at `record` (rule 5).
    fn feature(&mut self, record: usize, feature: Sym) -> Result<(), Stop> {
        if self.held[record].features.contains(&feature) {
            return Ok(());
        }
        let (candidates, index) = self.held[record].version.clone();
        if self.validator.request.policy.excludes_feature(
            &self.validator.names.read(),
            &candidates[index],
            feature,
            self.validator.now,
        ) {
            return Err(broken(
                "an enabled feature that the project supply-chain policy forbids",
            ));
        }
        self.held[record].features.push(feature);
        let declared = (candidates[index].features.iter())
            .find(|declared| declared.name == feature)
            .ok_or_else(|| broken("a feature that its version does not declare"))?;
        for &text in &declared.enables {
            match Entry::read(self.validator.names, text).map_err(exceeded)? {
                Entry::Feature(name) => self.work.push(Work::Feature(record, name)),
                Entry::Dep(dep) => self.work.push(Work::Optional(record, dep)),
                Entry::Weak(dep, wanted) => self.weak(record, dep, wanted)?,
                Entry::Implied(dep) => {
                    if self.held[record].optional.contains(&dep) {
                        self.work.push(Work::Feature(record, dep));
                    }
                }
            }
        }
        Ok(())
    }

    /// `x/f` at `record`: the feature `f` of each edge `x` that applies (rule 5).
    fn weak(&mut self, record: usize, dep: Sym, wanted: Sym) -> Result<(), Stop> {
        let (candidates, index) = self.held[record].version.clone();
        let on = self.held[record].optional.contains(&dep);
        for edge in candidates[index].deps.iter() {
            if edge.name == dep && (applies(edge) || (on && optional(edge, dep))) {
                self.bind((Some(record), self.held[record].package.1), edge, &[wanted], false)?;
            }
        }
        Ok(())
    }

    /// Turns on the optional dependency `name` at `record` (rule 6), and each entry `x/f` and `x?` that waits for it.
    fn optional(&mut self, record: usize, name: Sym) -> Result<(), Stop> {
        if self.held[record].optional.contains(&name) {
            return Ok(());
        }
        self.held[record].optional.push(name);
        let (candidates, index) = self.held[record].version.clone();
        let candidate = &candidates[index];
        let mut found = false;
        for (edge, dep) in (candidate.deps.iter().enumerate()).filter(|(_, dep)| optional(dep, name)) {
            found = true;
            let spec = dep.spec();
            if let Some(to) = self.bind(
                (Some(record), self.held[record].package.1),
                dep,
                &spec.features,
                spec.default_features,
            )? {
                self.held[record].edges.push((narrow(edge), narrow(to)));
            }
        }
        if !found {
            return Err(broken("`dep:` of no optional dependency"));
        }
        // A bind adds work and changes no list of features.
        for at in 0..self.held[record].features.len() {
            let feature = self.held[record].features[at];
            let Some(declared) = (candidate.features.iter()).find(|declared| declared.name == feature) else {
                continue;
            };
            for &text in &declared.enables {
                match Entry::read(self.validator.names, text).map_err(exceeded)? {
                    Entry::Weak(dep, wanted) if dep == name => self.weak(record, dep, wanted)?,
                    Entry::Implied(dep) if dep == name => self.work.push(Work::Feature(record, dep)),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Checks that a requirement or an edge binds each record, and rules 7 and 8. Then makes the accepted solution, with
    /// the record of each requirement in `requirements`.
    fn finish(mut self, requirements: &[Option<usize>]) -> Result<Solution, Stop> {
        // Rule 10 reads the buckets of each requirement, so it comes before the shared use of the validator.
        let request = self.validator.request;
        // Rules 9 and 10 compare requirements of one member on the same resolved package, including aliases.
        let mut bound: Vec<_> = request
            .requirements
            .iter()
            .zip(requirements)
            .filter_map(|(requirement, &to)| Some((requirement, to?)))
            .collect();
        let key = |&(requirement, to): &(&Requirement, usize)| {
            let (source, name, _) = &self.held[to].package;
            (requirement.member, source, *name)
        };
        bound.sort_unstable_by_key(key);
        let groups = || bound.chunk_by(|a, b| key(a) == key(b));
        let mut apart = false;
        for group in groups() {
            for (i, &(requirement, to)) in group.iter().enumerate() {
                for &(other, held) in &group[..i] {
                    if to != held {
                        apart |= self.validator.unites(requirement, other)?;
                    }
                }
            }
        }
        let validator = &self.validator;
        if self.held.iter().any(|held| !held.bound) {
            return Err(broken("a version that no requirement or edge binds"));
        }
        let names = validator.names.read();
        // Rule 9, for the edges of each record and then for the requirements of each member.
        let stale = |dep: &Dep, at: Option<&Candidate>, to: usize, other: usize| {
            let ((source, name, bucket), newer) = (&self.held[to].package, &self.held[other]);
            let (from, same, above) = &newer.package;
            let one = (source, name) == (from, same);
            one && bucket < above
                && want(dep).is_some_and(|(.., wanted, _, _)| {
                    (validator.prefer).takes((from, *same), wanted, &newer.candidate().version)
                })
                && accepts(newer.candidate(), &asked(&names, dep, at))
        };
        let edges = self.held.iter().any(|held| {
            let (candidate, deps) = (held.candidate(), &held.candidate().deps);
            (held.edges.iter()).any(|&(edge, to)| {
                (held.edges.iter())
                    .any(|&(_, other)| stale(&deps[edge as usize], Some(candidate), to as usize, other as usize))
            })
        });
        let members = groups().any(|group| {
            group
                .iter()
                .any(|&(requirement, to)| group.iter().any(|&(_, newer)| stale(&requirement.dep, None, to, newer)))
        });
        if edges || members {
            return Err(broken(
                "an edge that binds an older version than one that its package binds and that it matches",
            ));
        }
        if apart {
            return Err(broken("two requirements that apply together, which bind two versions"));
        }
        let mut by_links: FastMap<Sym, usize> = FastMap::default();
        // The records sort by name, so the records of one name are a run: from `first` to the record.
        let mut first = 0;
        for (record, held) in self.held.iter().enumerate() {
            let candidate = held.candidate();
            if let Some(links) = candidate.links {
                let member = (validator.request.roots.iter()).any(|member| member.links == Some(links));
                if by_links.insert(links, record).is_some() || member {
                    return Err(broken("two packages with one `links` value"));
                }
            }
            if self.held[first].candidate().name != candidate.name {
                first = record;
            }
            let forbidden = (self.held[first..record].iter()).any(|other| {
                (validator.request).forbids(&names, candidate.name, other.package.2, held.package.2, validator.now)
            });
            if forbidden {
                return Err(broken("two buckets that the duplicate policy forbids"));
            }
        }
        drop(names);
        let records = (self.held.into_iter())
            .map(|held| {
                let (mut edges, mut members) = (held.edges, held.members);
                edges.sort_unstable();
                members.sort_unstable();
                members.dedup();
                Record {
                    version: held.version,
                    edges,
                    members,
                }
            })
            .collect();
        let mut patches: Vec<_> = self.patches.into_iter().collect();
        patches.sort_unstable();
        Ok(Solution {
            patches,
            rejected: self.rejected,
            records,
            requirements: requirements.iter().map(|record| record.map(narrow)).collect(),
        })
    }
}
