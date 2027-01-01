//! One index file's solver record. Holds versions oldest first, each version's edge groups,
//! and cached version matches for requirements. It depends on the file alone, never on a request, so each resolve
//! that reads the file shares it. A resolve filters it by its policy, and maps the shared groups and sets onto the
//! versions that it keeps (`encode.rs`). The validator reads its versions alone.

use std::{io, sync::Arc};

use super::{Candidate, narrow};
use crate::{
    digest::Sink,
    format::{
        semver::{Op, Version, VersionReq},
        state::{Decoder, Persist, Writer},
    },
    model::{BitSet, Id, Names, Sym, hash::FastMap},
    project::{Dep, DepClass, Entry, Source, Target},
    sys::rt::Mutex,
};

#[cfg(test)]
mod tests;

/// What an edge requires: a package by source and name, a requirement, features, and `default`. Edges with equal wants
/// share their facts.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Want {
    source: Source,
    name: Sym,
    version: Option<VersionReq>,
    features: Vec<Sym>,
    default: bool,
}

/// What an edge requires, borrowed from the edge: the source, the name, the requirement, the features, and `default`.
pub(crate) type Written<'a> = (&'a Source, Sym, Option<&'a VersionReq>, &'a [Sym], bool);

/// What edges ask of a package: the first requirement, each requested feature, and `default`.
/// Guesses follow these facts. An unknown edge enables no feature or default.
/// Features only grow across edges.
#[derive(Clone, Debug, Default)]
pub(crate) struct Asked {
    requirement: Option<VersionReq>,
    features: Vec<Sym>,
    default: bool,
}

impl Asked {
    pub(crate) fn of((_, _, requirement, features, default): Written<'_>) -> Self {
        Self {
            requirement: requirement.cloned(),
            features: features.to_vec(),
            default,
        }
    }

    pub(crate) fn with(mut self, wanted: Vec<Sym>) -> Self {
        for feature in wanted {
            if !self.features.contains(&feature) {
                self.features.push(feature);
            }
        }
        self
    }

    /// Adds what another edge asks: its features and its `default`. The first requirement stays.
    pub(crate) fn add(&mut self, other: &Self) -> bool {
        let mut changed = false;
        if self.requirement.is_none() && other.requirement.is_some() {
            self.requirement.clone_from(&other.requirement);
            changed = true;
        }
        for feature in &other.features {
            if !self.features.contains(feature) {
                self.features.push(*feature);
                changed = true;
            }
        }
        changed |= other.default && !self.default;
        self.default |= other.default;
        changed
    }
}

impl Want {
    /// What `dep` requires, with the features `features`, or `None` for an edge inside the workspace.
    pub(super) fn of<'a>(dep: &'a Dep, features: &'a [Sym], default: bool) -> Option<Written<'a>> {
        let Target::External(written) = &dep.target else {
            return None;
        };
        Some((
            &written.source,
            written.name,
            written.version.as_ref(),
            features,
            default,
        ))
    }

    pub(super) fn new((source, name, version, features, default): Written<'_>) -> Self {
        Self {
            source: source.clone(),
            name,
            version: version.cloned(),
            features: features.to_vec(),
            default,
        }
    }

    pub(super) fn written(&self) -> Written<'_> {
        (
            &self.source,
            self.name,
            self.version.as_ref(),
            &self.features,
            self.default,
        )
    }
}

/// The versions that a requirement matches, as a set over the versions of a record.
pub(super) type Matches = Arc<BitSet<Candidate>>;

/// The versions of one package from one source, as one index file lists them, ready for the solver.
#[derive(Debug)]
pub struct Versions {
    candidates: Arc<[Candidate]>,
    /// The want of each edge group.
    wants: Vec<Want>,
    /// The edges of each version outside the workspace and the dev table.
    /// Required edges come first, then optional edges by name. Each run keeps the written order.
    /// The count ends the required run. Each edge holds its index in the version and its group.
    edges: Vec<(Vec<(u32, u32)>, usize)>,
    /// The versions that each requirement matches, made at its first use: with no requirement, and by requirement.
    matches: Mutex<(Option<Matches>, FastMap<VersionReq, Matches>)>,
}

impl Versions {
    /// The record of `candidates`, the versions that one index file lists.
    #[must_use]
    pub fn new(mut candidates: Vec<Candidate>) -> Self {
        // A stable sort, so two versions that compare equal keep the order of the file.
        candidates.sort_by(|a, b| a.version.cmp(&b.version));
        let mut wants = Vec::new();
        let mut edges = Vec::with_capacity(candidates.len());
        // The group of each want, found in one lookup. The key borrows the edge, so only a new group copies its want.
        let mut found: FastMap<Written<'_>, u32> = FastMap::default();
        for candidate in &candidates {
            let mut grouped = Vec::new();
            for (edge, dep) in candidate.deps.iter().enumerate() {
                let spec = dep.spec();
                let Some(written) = Want::of(dep, &spec.features, spec.default_features) else {
                    continue;
                };
                if dep.class == DepClass::Test {
                    continue;
                }
                let group = *found.entry(written).or_insert_with(|| {
                    wants.push(Want::new(written));
                    narrow(wants.len() - 1)
                });
                grouped.push((narrow(edge), group));
            }
            // Keep each activation together, with its edges in their original order.
            grouped.sort_by_key(|&(edge, _)| {
                let dep = &candidate.deps[edge as usize];
                dep.spec().optional.then_some(dep.name)
            });
            let required = grouped.partition_point(|&(edge, _)| !candidate.deps[edge as usize].spec().optional);
            edges.push((grouped, required));
        }
        drop(found);
        Self {
            candidates: candidates.into(),
            wants,
            edges,
            matches: Mutex::new((None, FastMap::default())),
        }
    }

    /// The candidates, to give each one its entry of the checksum log before the record is shared.
    pub(crate) fn candidates_mut(&mut self) -> &mut [Candidate] {
        Arc::make_mut(&mut self.candidates)
    }

    /// Each version, oldest first.
    #[must_use]
    pub fn candidates(&self) -> &Arc<[Candidate]> {
        &self.candidates
    }

    /// Bytes in the main tables of an index for the read-ahead budget. Shared names and nested strings stay out.
    pub(crate) fn table_bytes(&self) -> usize {
        use std::mem::size_of_val;
        let mut bytes = size_of_val(&*self.candidates) + size_of_val(&*self.wants) + size_of_val(&*self.edges);
        for (candidate, (edges, _)) in self.candidates.iter().zip(&self.edges) {
            bytes += size_of_val(&*candidate.deps) + size_of_val(&*candidate.features) + size_of_val(&**edges);
        }
        bytes
    }

    /// The edges of the version that a resolve likely takes, with each requested feature.
    /// Required edges always enter. Requested features can enable optional edges.
    /// Select the newest listed preference, else the newest non-yanked release that matches the first requirement.
    /// Else select the newest non-yanked release. These are guesses. A solve can ignore them.
    ///
    /// # Errors
    ///
    /// The names cannot take a name of an entry.
    pub(crate) fn likely(
        &self,
        preferred: &[Version],
        asked: &Asked,
        names: &Names,
    ) -> io::Result<Vec<(Written<'_>, Vec<Sym>)>> {
        let newest = |keep: &dyn Fn(&Candidate) -> bool| self.candidates.iter().rposition(keep);
        let release = |candidate: &Candidate| !candidate.yanked && candidate.version.pre.is_empty();
        let matched = |candidate: &Candidate| {
            (asked.requirement.as_ref()).is_none_or(|wanted| wanted.matches(&candidate.version))
        };
        let index = newest(&|candidate| preferred.contains(&candidate.version))
            .or_else(|| newest(&|candidate| release(candidate) && matched(candidate)))
            .or_else(|| newest(&release));
        let Some(index) = index else {
            return Ok(Vec::new());
        };
        let candidate = &self.candidates[index];
        let mut on: Vec<Sym> = asked.features.clone();
        on.extend(asked.default.then(|| names.read().get(b"default")).flatten());
        let mut active: Vec<Sym> = self
            .edges(index, None)
            .map(|(edge, _)| candidate.deps[edge as usize].name)
            .collect();
        let (mut seen, mut weak, mut implied) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            while let Some(feature) = on.pop() {
                if seen.contains(&feature) {
                    continue;
                }
                seen.push(feature);
                let declared = candidate.features.iter().find(|declared| declared.name == feature);
                for &entry in declared.map_or(&[][..], |declared| &declared.enables) {
                    match Entry::read(names, entry)? {
                        Entry::Feature(next) => on.push(next),
                        Entry::Dep(dep) => active.push(dep),
                        Entry::Weak(dep, wanted) => weak.push((dep, wanted)),
                        Entry::Implied(dep) => implied.push(dep),
                    }
                }
            }
            on.extend(implied.extract_if(.., |dep| active.contains(dep)));
            if on.is_empty() {
                break;
            }
        }
        active.sort_unstable();
        active.dedup();
        Ok((self.edges(index, None))
            .chain(active.iter().flat_map(|&dep| self.edges(index, Some(dep))))
            .map(|(edge, group)| {
                let dep = candidate.deps[edge as usize].name;
                let wanted = (weak.iter())
                    .filter(|(of, _)| *of == dep)
                    .map(|&(_, wanted)| wanted)
                    .collect();
                (self.want(group), wanted)
            })
            .collect())
    }

    /// The grouped edges of version `index`: required edges, or optional edges named `name`.
    /// Each is its index in the version and its group.
    pub(super) fn edges(&self, index: usize, name: Option<Sym>) -> impl Iterator<Item = (u32, u32)> + '_ {
        let (edges, required) = &self.edges[index];
        let edges = match name {
            None => &edges[..*required],
            Some(name) => {
                let edges = &edges[*required..];
                let key = |&(edge, _): &(u32, u32)| self.candidates[index].deps[edge as usize].name;
                let start = edges.partition_point(|edge| key(edge) < name);
                let end = edges.partition_point(|edge| key(edge) <= name);
                &edges[start..end]
            }
        };
        edges.iter().copied()
    }

    pub(super) fn groups(&self) -> usize {
        self.wants.len()
    }

    pub(super) fn want(&self, group: u32) -> Written<'_> {
        self.wants[group as usize].written()
    }

    /// The versions that `requirement` matches, each version with no requirement. Made once for each requirement.
    pub(super) fn matches(&self, requirement: Option<&VersionReq>) -> Matches {
        let mut memo = self.matches.lock();
        let (any, by) = &mut *memo;
        let found = match requirement {
            Some(requirement) => by.get(requirement),
            None => any.as_ref(),
        };
        if let Some(found) = found {
            return Arc::clone(found);
        }
        let set = if let Some(requirement) = requirement {
            let mut set = BitSet::new(self.candidates.len());
            // These operators cannot match an earlier numeric version or another major version.
            // Keep prereleases at the lower bound. Only the full requirement can decide whether to take them.
            let mut range = 0..self.candidates.len();
            if let Some(first) = requirement.comparators().first()
                && matches!(first.op(), Op::Exact | Op::Wildcard | Op::Caret | Op::Tilde)
            {
                let lower = (first.major(), first.minor().unwrap_or(0), first.patch().unwrap_or(0));
                let start = self.candidates.partition_point(|candidate| {
                    let v = &candidate.version;
                    (v.major, v.minor, v.patch) < lower
                });
                let count =
                    self.candidates[start..].partition_point(|candidate| candidate.version.major == first.major());
                range = start..start + count;
            }
            for index in range {
                if requirement.matches(&self.candidates[index].version) {
                    set.insert(Id::from_index(index).expect("a version index"));
                }
            }
            set
        } else {
            BitSet::full(self.candidates.len())
        };
        let set = Arc::new(set);
        match requirement {
            Some(requirement) => by.insert(requirement.clone(), Arc::clone(&set)),
            None => any.replace(Arc::clone(&set)),
        };
        set
    }
}

/// An index file's store record. Holds candidates in record order, each edge group's want, and each
/// version's grouped edges. The memo of matches starts empty.
impl Persist for Versions {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.seq(&self.candidates, |e, candidate| candidate.encode(e));
        e.seq(&self.wants, |e, want| {
            want.source.encode(e);
            want.name.encode(e);
            want.version.encode(e);
            want.features.encode(e);
            want.default.encode(e);
        });
        e.seq(&self.edges, |e, (edges, required)| {
            e.seq(edges, |e, (edge, group)| {
                e.u32(*edge);
                e.u32(*group);
            });
            e.u32(narrow(*required));
        });
    }

    /// Require sorted versions and a valid edge and group for each reference.
    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let candidates: Vec<Candidate> = d.seq(Candidate::decode)?;
        let wants = d.seq(|d| {
            Some(Want {
                source: Persist::decode(d)?,
                name: Persist::decode(d)?,
                version: Persist::decode(d)?,
                features: Persist::decode(d)?,
                default: Persist::decode(d)?,
            })
        })?;
        let mut edges: Vec<(Vec<(u32, u32)>, usize)> =
            d.seq(|d| Some((d.seq(|d| Some((d.u32()?, d.u32()?)))?, d.u32()? as usize)))?;
        let valid = edges.len() == candidates.len()
            && candidates.is_sorted_by(|a, b| a.version <= b.version)
            && (edges.iter().zip(&candidates)).all(|((grouped, required), candidate)| {
                *required <= grouped.len()
                    && (grouped.iter())
                        .all(|&(edge, group)| (edge as usize) < candidate.deps.len() && (group as usize) < wants.len())
            });
        // The optional edges sort by the symbols of their names, which each run gives in its own order. A stable sort
        // keeps the written order of the edges of one name.
        for ((grouped, required), candidate) in edges.iter_mut().zip(&candidates).filter(|_| valid) {
            grouped[*required..].sort_by_key(|&(edge, _)| candidate.deps[edge as usize].name);
        }
        valid.then(|| Self {
            candidates: candidates.into(),
            wants,
            edges,
            matches: Mutex::new((None, FastMap::default())),
        })
    }
}
