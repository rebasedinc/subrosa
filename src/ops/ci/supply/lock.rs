//! All package identities in the Cargo lock and each native solution.
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::{Cx, Failure, Query},
    format::{lock, semver::Version, state::persist},
    plan,
    project::{self, Root, Source},
    resolve, source, store, toolchain,
    vcs::Revision,
};
use std::collections::{BTreeMap, BTreeSet, btree_map};

#[derive(Debug)]
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) version: Version,
    pub(super) source: Source,
    pub(super) dir: String,
    pub(super) parents: Vec<String>,
    pub(super) wildcards: Vec<String>,
    pub(super) member: bool,
    pub(super) skip_duplicates: bool,
}
persist!(Entry {
    name,
    version,
    source,
    dir,
    parents,
    wildcards,
    member,
    skip_duplicates
});

pub(super) struct Coverage;

fn invalid(why: String) -> Failure {
    vec![Diagnostic::error("SR6019", why)]
}

struct Item {
    entry: Entry,
    checksum: Option<Sha256>,
    revision: Option<String>,
    children: Vec<usize>,
}

#[derive(Default)]
struct Graph {
    ids: BTreeMap<(String, Version, Source, Option<String>), usize>,
    items: Vec<Item>,
}

impl Graph {
    fn insert(
        &mut self,
        name: String,
        version: Version,
        source: Source,
        revision: Option<String>,
        checksum: Option<Sha256>,
        dir: String,
    ) -> Result<usize, Failure> {
        let id = self.items.len();
        match self.ids.entry((name, version, source, revision)) {
            btree_map::Entry::Occupied(held) => {
                let id = *held.get();
                if self.items[id].checksum != checksum {
                    let entry = &self.items[id].entry;
                    return Err(invalid(format!("two checksums for {} {}", entry.name, entry.version)));
                }
                Ok(id)
            }
            btree_map::Entry::Vacant(slot) => {
                let (name, version, source, revision) = slot.key().clone();
                slot.insert(id);
                self.items.push(Item {
                    entry: Entry {
                        name,
                        version,
                        source,
                        dir,
                        parents: Vec::new(),
                        wildcards: Vec::new(),
                        member: false,
                        skip_duplicates: false,
                    },
                    checksum,
                    revision,
                    children: Vec::new(),
                });
                Ok(id)
            }
        }
    }

    fn native(
        &mut self,
        records: &[lock::Package],
        members: &[lock::Member],
        locals: &mut BTreeMap<(String, Version), String>,
        member_ids: &BTreeMap<String, usize>,
    ) -> Result<(), Failure> {
        let mut by_id = BTreeMap::new();
        for r in records {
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
            let id = self.insert(name, r.version.clone(), source, r.revision.clone(), r.checksum, dir)?;
            by_id.insert(r.identity.as_str(), id);
        }
        let deps = records.iter().map(|r| (by_id[&*r.identity], &r.deps)).chain(
            members
                .iter()
                .filter_map(|m| member_ids.get(&m.name).map(|&id| (id, &m.deps))),
        );
        for (id, deps) in deps {
            self.items[id]
                .children
                .extend(deps.iter().filter_map(|dep| by_id.get(dep.as_str()).copied()));
        }
        Ok(())
    }

    fn cargo(
        &mut self,
        cargo: &[lock::cargo::Locked],
        locals: &BTreeMap<(String, Version), String>,
        registries: &[(String, String)],
    ) -> Result<(), Failure> {
        let mut ids = Vec::with_capacity(cargo.len());
        for r in cargo {
            let (source, revision) = if let Some(s) = resolve::cargo_source(r) {
                s
            } else if let Some(index) = r
                .source
                .as_deref()
                .and_then(|s| s.strip_prefix("registry+").or_else(|| s.strip_prefix("sparse+")))
            {
                let registry = registries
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
            ids.push(self.insert(
                r.name.clone(),
                r.version.clone(),
                source,
                revision,
                r.checksum,
                String::new(),
            )?);
        }
        for (id, children) in ids.iter().zip(resolve::cargo_edges(cargo)) {
            self.items[*id].children.extend(children.into_iter().map(|i| ids[i]));
        }
        Ok(())
    }

    async fn acquire(&mut self, cx: &mut Cx<'_>, root: &Root) -> Result<(), Failure> {
        let mut wanted = plan::Locked::default();
        let mut git = BTreeSet::new();
        for item in &mut self.items {
            let e = &mut item.entry;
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
        for item in &mut self.items {
            let e = &mut item.entry;
            if e.dir.is_empty()
                && let Some(rev) = &item.revision
            {
                let tree = store::git_dir(rev);
                let receipt = cx
                    .store()
                    .and_then(|p| store::Store::new(p.to_path_buf()).read_git_receipt(&tree))
                    .ok_or_else(|| invalid(format!("missing Git tree for {}", e.name)))?;
                let (_, dir, _) = receipt
                    .packages
                    .iter()
                    .find(|(name, _, _)| name == &e.name)
                    .ok_or_else(|| invalid(format!("missing Git package {}", e.name)))?;
                e.dir = if dir.is_empty() { tree } else { format!("{tree}/{dir}") };
            }
        }
        Ok(())
    }

    async fn finish(
        mut self,
        cx: &mut Cx<'_>,
        root: &Root,
        policy: &project::supply::Supply,
    ) -> Result<Vec<Entry>, Failure> {
        let mut parents = vec![BTreeSet::new(); self.items.len()];
        for item in &mut self.items {
            item.children.sort_unstable();
            item.children.dedup();
            for &child in &item.children {
                parents[child].insert(item.entry.name.clone());
            }
        }
        // A Cargo lock includes dependencies for every target. Only declared target edges can extend a subtree waiver.
        let trees = policy
            .skip_duplicates
            .iter()
            .any(|rule| rule.depth.is_some_and(|d| d > 1));
        let wildcards = policy.wildcards.as_deref().is_some_and(|level| level != "allow");
        if wildcards || (trees && !policy.targets.is_empty()) {
            let mut targets = Vec::new();
            if !policy.targets.is_empty() {
                let selection = cx.get::<project::Selected>(root).await?;
                let selection = super::compiler(&selection);
                for target in &policy.targets {
                    targets.push(
                        cx.get::<toolchain::Target>(&(selection.clone(), target.clone(), None))
                            .await?,
                    );
                }
            }
            for i in 0..self.items.len() {
                let item = &self.items[i];
                if item.children.is_empty() {
                    continue;
                }
                let e = &item.entry;
                let package = match &e.source {
                    Source::Path(_) if e.member => {
                        cx.get::<project::Resolve>(&(root.clone(), e.dir.clone().into()))
                            .await?
                    }
                    Source::Path(_) => {
                        cx.get::<project::Dependency>(&(root.dir.clone(), e.dir.clone().into()))
                            .await?
                    }
                    _ => cx.get::<source::Acquired>(&e.dir).await?,
                };
                let inspect_wildcards = wildcards && !matches!(e.source, Source::Git { .. });
                let children = std::mem::take(&mut self.items[i].children);
                let names = cx.names().read();
                let mut admitted = BTreeSet::new();
                for dep in &package.deps {
                    if !targets.is_empty()
                        && dep
                            .spec()
                            .when
                            .as_ref()
                            .is_some_and(|when| !targets.iter().any(|t| t.admits(when) == Some(true)))
                    {
                        continue;
                    }
                    let (name, req) = match &dep.target {
                        project::Target::Member(id) => (names.text(*id), None),
                        project::Target::External(req) => (names.text(req.name), req.version.as_ref()),
                        project::Target::Crate(_) => continue,
                    };
                    let mut linked = false;
                    for &child in &children {
                        let e = &self.items[child].entry;
                        if e.name == name && req.is_none_or(|r| r.matches(&e.version)) {
                            admitted.insert(child);
                            linked = true;
                        }
                    }
                    if inspect_wildcards && linked && super::wildcard_target(dep, &package, policy).is_some() {
                        self.items[i].entry.wildcards.push(names.text(dep.name).to_owned());
                    }
                }
                self.items[i].children = admitted.into_iter().collect();
            }
        }
        let skipped = super::exempt(
            &policy.skip_duplicates,
            self.items
                .iter()
                .map(|i| (i.entry.name.as_str(), Some(&i.entry.version))),
            |i| self.items[i].children.iter().copied(),
        );
        Ok(self
            .items
            .into_iter()
            .zip(parents)
            .enumerate()
            .map(|(i, (item, parents))| Entry {
                parents: parents.into_iter().collect(),
                skip_duplicates: skipped.contains(&i),
                ..item.entry
            })
            .collect())
    }
}

impl Query for Coverage {
    const NAME: &'static str = "SupplyLockCoverage";
    type Key = Root;
    type Value = Vec<Entry>;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Vec<Entry>, Failure> {
        let outline = cx.get::<project::Load>(root).await?;
        let mut graph = Graph::default();
        let mut locals = BTreeMap::new();
        let mut members = BTreeMap::new();
        for dir in outline.packages.iter() {
            let p = cx.get::<project::Resolve>(&(root.clone(), dir.to_path_buf())).await?;
            let name = cx.names().read().text(p.name).to_owned();
            let version = p.version.as_deref().cloned().unwrap_or_else(|| Version::new(0, 0, 0));
            let dir = dir.to_string_lossy().into_owned();
            locals.insert((name.clone(), version.clone()), dir.clone());
            let id = graph.insert(name.clone(), version, Source::Path(dir.clone()), None, None, dir)?;
            graph.items[id].entry.member = true;
            members.insert(name, id);
        }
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
                graph.native(records, &lock.members, &mut locals, &members)?;
            }
        }
        if let Some(bytes) = cx.read(&root.dir.join("Cargo.lock")).await? {
            let cargo =
                lock::cargo::read(&bytes).map_err(|e| invalid(format!("cannot check Cargo.lock: {}", e.message)))?;
            graph.cargo(&cargo, &locals, &outline.settings.registries)?;
        } else if !locked {
            return Err(invalid(
                "the full-lock check needs a Cargo.lock or subrosa.lock file".into(),
            ));
        }
        graph.acquire(cx, root).await?;
        let default = project::supply::Supply::default();
        graph
            .finish(cx, root, outline.settings.supply.as_deref().unwrap_or(&default))
            .await
    }
}
