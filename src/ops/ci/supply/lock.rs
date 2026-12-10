//! The package identities and sources from every native solution and the original Cargo lock.
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::{Cx, Failure, Query},
    format::{lock, semver::Version, state::persist},
    plan,
    project::{self, Root, Source},
    resolve, source, store,
    vcs::Revision,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) version: Version,
    pub(super) source: Source,
    pub(super) dir: String,
    pub(super) parents: Vec<String>,
    pub(super) member: bool,
    pub(super) skip_duplicates: bool,
}
persist!(Entry {
    name,
    version,
    source,
    dir,
    parents,
    member,
    skip_duplicates
});

pub(super) struct Coverage;

struct Item {
    entry: Entry,
    checksum: Option<Sha256>,
    revision: Option<String>,
}

impl Query for Coverage {
    const NAME: &'static str = "SupplyLockCoverage";
    type Key = Root;
    type Value = Vec<Entry>;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Vec<Entry>, Failure> {
        let invalid = |why: String| vec![Diagnostic::error("SR6019", why)];
        let outline = cx.get::<project::Load>(root).await?;
        let mut all = BTreeMap::new();
        let mut locals = BTreeMap::new();
        for dir in outline.packages.iter() {
            let p = cx.get::<project::Resolve>(&(root.clone(), dir.to_path_buf())).await?;
            if let Some(v) = p.version.as_deref() {
                let name = cx.names().read().text(p.name).to_owned();
                let dir = dir.to_string_lossy().into_owned();
                locals.insert((name.clone(), v.clone()), dir.clone());
                let source = Source::Path(dir.clone());
                let entry = Entry {
                    name: name.clone(),
                    version: v.clone(),
                    source: source.clone(),
                    dir,
                    parents: Vec::new(),
                    member: true,
                    skip_duplicates: false,
                };
                all.insert(
                    (name, v.clone(), source, None),
                    Item {
                        entry,
                        checksum: None,
                        revision: None,
                    },
                );
            }
        }
        let rules = outline
            .settings
            .supply
            .as_deref()
            .map_or(&[][..], |s| s.skip_duplicates.as_slice());
        let mut locked = false;
        for (index, domain) in outline.domains.iter().enumerate() {
            let file = resolve::file(index, &domain.name);
            let Some(bytes) = cx.read(&root.native().join(&file)).await? else {
                continue;
            };
            let lock::Read::One(lock) =
                lock::read(&bytes).map_err(|e| invalid(format!("cannot check {file}: {}", e.message)))?
            else {
                return Err(invalid(format!(
                    "resolve the merge conflict in {file} before the full-lock check"
                )));
            };
            locked = true;
            for records in std::iter::once(&lock.packages).chain(lock.solutions.iter().map(|(_, records)| records)) {
                let by_id: BTreeMap<_, _> = records
                    .iter()
                    .enumerate()
                    .map(|(i, r)| (r.identity.as_str(), i))
                    .collect();
                let nodes = records
                    .iter()
                    .map(|r| (lock::name_of(&r.identity), Some(&r.version)))
                    .chain(lock.members.iter().map(|m| {
                        let version = locals.keys().find(|(name, _)| name == &m.name).map(|(_, v)| v);
                        (m.name.as_str(), version)
                    }));
                let skipped = super::exempt(rules, nodes, |i| {
                    let deps = if i < records.len() {
                        &records[i].deps
                    } else {
                        &lock.members[i - records.len()].deps
                    };
                    deps.iter().filter_map(|id| by_id.get(id.as_str()).copied())
                });
                let mut parents = BTreeMap::<&str, BTreeSet<&str>>::new();
                for record in records {
                    for dep in &record.deps {
                        parents.entry(dep).or_default().insert(lock::name_of(&record.identity));
                    }
                }
                for m in &lock.members {
                    for dep in &m.deps {
                        parents.entry(dep).or_default().insert(&m.name);
                    }
                }
                for (position, r) in records.iter().enumerate() {
                    let (name, _, source) = resolve::identity_of(&r.identity)
                        .ok_or_else(|| invalid(format!("invalid locked source for {}", r.identity)))?;
                    let dir = if let Source::Path(path) = &source {
                        locals.insert((name.clone(), r.version.clone()), path.clone());
                        path.clone()
                    } else {
                        store::locked_source(r)
                            .ok_or_else(|| invalid(format!("no immutable source for {}", r.identity)))?
                            .1
                    };
                    let key = (name.clone(), r.version.clone(), source.clone(), r.revision.clone());
                    let held = all.entry(key).or_insert_with(|| Item {
                        entry: Entry {
                            name,
                            version: r.version.clone(),
                            source,
                            dir,
                            parents: Vec::new(),
                            member: false,
                            skip_duplicates: false,
                        },
                        checksum: r.checksum,
                        revision: r.revision.clone(),
                    });
                    held.entry.skip_duplicates |= skipped.contains(&position);
                    if held.checksum != r.checksum {
                        return Err(invalid(format!("two checksums for {}", r.identity)));
                    }
                    if let Some(set) = parents.get(r.identity.as_str()) {
                        held.entry.parents.extend(set.iter().map(|s| (*s).to_owned()));
                    }
                }
            }
        }
        if let Some(bytes) = cx.read(&root.dir.join("Cargo.lock")).await? {
            locked = true;
            let cargo =
                lock::cargo::read(&bytes).map_err(|e| invalid(format!("cannot check Cargo.lock: {}", e.message)))?;
            let graph = resolve::cargo_edges(&cargo);
            let skipped = super::exempt(rules, cargo.iter().map(|r| (r.name.as_str(), Some(&r.version))), |i| {
                graph[i].iter().copied()
            });
            let mut parents = vec![Vec::new(); cargo.len()];
            for (i, children) in graph.iter().enumerate() {
                for &child in children {
                    parents[child].push(cargo[i].name.as_str());
                }
            }
            for (position, r) in cargo.iter().enumerate() {
                let (source, revision) = if let Some(s) = resolve::cargo_source(r) {
                    s
                } else if let Some(index) = r
                    .source
                    .as_deref()
                    .and_then(|s| s.strip_prefix("registry+").or_else(|| s.strip_prefix("sparse+")))
                {
                    let registry = outline
                        .settings
                        .registries
                        .iter()
                        .find(|(_, url)| {
                            url.trim_start_matches("sparse+").trim_end_matches('/') == index.trim_end_matches('/')
                        })
                        .map_or(index, |(name, _)| name);
                    (Source::Registry(registry.into()), None)
                } else if r.source.is_none() {
                    let dir = locals.get(&(r.name.clone(), r.version.clone())).ok_or_else(|| {
                        invalid(format!(
                            "Cargo.lock does not locate the manifest for {} {}",
                            r.name, r.version
                        ))
                    })?;
                    (Source::Path(dir.clone()), None)
                } else {
                    return Err(invalid(format!("unknown source for {} {}", r.name, r.version)));
                };
                let key = (r.name.clone(), r.version.clone(), source.clone(), revision.clone());
                let held = all.entry(key).or_insert_with(|| Item {
                    entry: Entry {
                        name: r.name.clone(),
                        version: r.version.clone(),
                        source,
                        dir: String::new(),
                        parents: Vec::new(),
                        member: false,
                        skip_duplicates: false,
                    },
                    checksum: r.checksum,
                    revision,
                });
                if held.checksum != r.checksum {
                    return Err(invalid(format!(
                        "Cargo.lock has a different checksum for {} {}",
                        r.name, r.version
                    )));
                }
                held.entry.skip_duplicates |= skipped.contains(&position);
                held.entry
                    .parents
                    .extend(parents[position].iter().map(|name| (*name).to_owned()));
            }
        }
        if !locked {
            return Err(invalid(
                "the full-lock check needs a Cargo.lock or subrosa.lock file".into(),
            ));
        }
        let mut wanted = plan::Locked::default();
        let mut git = BTreeSet::new();
        for item in all.values_mut() {
            let e = &mut item.entry;
            e.parents.sort();
            e.parents.dedup();
            match &e.source {
                Source::Registry(registry) => {
                    let checksum = item
                        .checksum
                        .ok_or_else(|| invalid(format!("missing archive checksum for {} {}", e.name, e.version)))?;
                    e.dir = store::source_dir(&e.name, &e.version, &checksum);
                    wanted.trees.push(source::Tree {
                        dir: e.dir.clone(),
                        name: e.name.clone(),
                        version: e.version.clone(),
                        registry: registry.to_string(),
                        checksum,
                    });
                }
                Source::Git { url, .. } => {
                    let rev = item
                        .revision
                        .as_deref()
                        .and_then(Revision::parse)
                        .ok_or_else(|| invalid(format!("missing Git revision for {}", e.name)))?;
                    let tree = store::git_dir(&rev.to_string());
                    if git.insert(tree.clone()) {
                        wanted
                            .revisions
                            .push((if e.dir.is_empty() { tree } else { e.dir.clone() }, url.clone(), rev));
                    }
                }
                Source::Path(dir) => e.dir.clone_from(dir),
            }
        }
        let mut errors = Vec::new();
        plan::acquire(cx, root, wanted, &mut errors).await?;
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut entries = Vec::with_capacity(all.len());
        for item in all.into_values() {
            let mut entry = item.entry;
            if entry.dir.is_empty()
                && let Some(rev) = item.revision
            {
                let tree = store::git_dir(&rev);
                let store = cx.store().map(std::path::Path::to_path_buf);
                let receipt = store
                    .and_then(|p| store::Store::new(p).read_git_receipt(&tree))
                    .ok_or_else(|| invalid(format!("missing Git tree for {}", entry.name)))?;
                let (_, dir, _) = receipt
                    .packages
                    .iter()
                    .find(|(name, _, _)| name == &entry.name)
                    .ok_or_else(|| invalid(format!("missing Git package {}", entry.name)))?;
                entry.dir = if dir.is_empty() { tree } else { format!("{tree}/{dir}") };
            }
            entries.push(entry);
        }
        Ok(entries)
    }
}
