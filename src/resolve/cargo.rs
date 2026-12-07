//! Cargo locks the optional dependency of a weak feature reference before it narrows the build features.
//! Project this rule into the existing solver only for Cargo export.

use std::sync::Arc;

use crate::{
    diagnostic::Diagnostic,
    engine::exceeded,
    format::semver::{Bucket, Version},
    model::{Interner, Names, Sym, hash::FastMap},
    project::{Dep, DepClass, Entry, Feature, Source},
};

use super::{Versions, Written};

/// The optional dependency named by an entry such as `dep?/feature`.
fn optional(entry: Sym, deps: &[Dep], names: &Interner) -> Option<Sym> {
    let Entry::Weak(alias, _) = Entry::parse(names.text(entry)) else {
        return None;
    };
    let name = names.get(alias.as_bytes())?;
    deps.iter()
        .any(|dep| dep.name == name && dep.spec().optional && dep.class != DepClass::Test)
        .then_some(name)
}

/// Whether the Cargo lock can need a dependency outside the native graph.
pub(crate) fn needs(deps: &[Dep], features: &[Feature], names: &Interner) -> bool {
    features
        .iter()
        .flat_map(|feature| &feature.enables)
        .any(|&entry| optional(entry, deps, names).is_some())
}

/// Each native package version by source, name, and compatibility group.
pub(super) type Fixed = FastMap<(Source, Sym), Vec<(Bucket, Version)>>;

/// The versions of a package with Cargo's lock-time feature rules.
pub(super) struct Index<'a, I> {
    index: I,
    names: &'a Names,
    fixed: Fixed,
    records: FastMap<(Source, Sym), Arc<Versions>>,
}

impl<'a, I> Index<'a, I> {
    pub(super) fn new(index: I, names: &'a Names, fixed: Fixed) -> Self {
        Self {
            index,
            names,
            fixed,
            records: FastMap::default(),
        }
    }
}

impl<I: super::Index> super::Index for Index<'_, I> {
    fn versions(&mut self, source: &Source, name: Sym) -> Result<Arc<Versions>, Diagnostic> {
        let key = (source.clone(), name);
        if let Some(held) = self.records.get(&key) {
            return Ok(Arc::clone(held));
        }
        let mut versions = self.index.versions(source, name)?;
        let names = self.names.read();
        let changes = versions
            .candidates()
            .iter()
            .any(|candidate| needs(&candidate.deps, &candidate.features, &names));
        drop(names);
        let fixed = self.fixed.get(&key);
        let permitted = |candidate: &super::Candidate| {
            let bucket = candidate.version.compat_bucket();
            fixed
                .into_iter()
                .flatten()
                .all(|(held, version)| *held != bucket || *version == candidate.version)
        };
        if changes || versions.candidates().iter().any(|candidate| !permitted(candidate)) {
            let mut candidates: Vec<_> = versions
                .candidates()
                .iter()
                .filter(|candidate| permitted(candidate))
                .cloned()
                .collect();
            for candidate in &mut candidates {
                for feature in &mut candidate.features {
                    let required: Vec<String> = {
                        let names = self.names.read();
                        feature
                            .enables
                            .iter()
                            .filter_map(|&entry| optional(entry, &candidate.deps, &names))
                            .map(|dep| format!("dep:{}", names.text(dep)))
                            .collect()
                    };
                    for dep in required {
                        let dep = self.names.intern(&dep).map_err(exceeded)?;
                        if !feature.enables.contains(&dep) {
                            feature.enables.push(dep);
                        }
                    }
                }
            }
            versions = Arc::new(Versions::new(candidates));
        }
        self.records.insert(key, Arc::clone(&versions));
        Ok(versions)
    }

    fn want(&mut self, written: Written<'_>) {
        self.index.want(written);
    }
}
