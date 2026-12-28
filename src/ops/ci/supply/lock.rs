//! Package identities from the Cargo locks and native solutions in the audit scope.
mod scan;
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::{Cx, Failure, Query, Value},
    format::{lock, semver::Version, state::persist},
    model::{Interner, Sym},
    plan,
    project::{self, Dep, DepClass, Package, Root, Source},
    resolve, source, store, toolchain,
    vcs::Revision,
};
use std::collections::{BTreeMap, BTreeSet, btree_map};

#[derive(Debug)]
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) version: Version,
    pub(super) source: Source,
    pub(super) checksum: Option<Sha256>,
    pub(super) revision: Option<String>,
    pub(super) dir: String,
    pub(super) parents: Vec<String>,
    /// The package before it on its shortest path from a member, with the feature that adds it. A path without test and
    /// build dependencies goes first, because a rule can leave these out.
    pub(super) before: Option<(usize, Option<String>)>,
    pub(super) wildcards: Vec<String>,
    pub(super) constraints: Vec<crate::format::semver::VersionReq>,
    pub(super) member: bool,
    pub(super) scan: Option<Box<scan::ResultSet>>,
    pub(super) vet: Option<(bool, String)>,
    pub(super) excluded: bool,
    pub(super) skip_license: bool,
    pub(super) skip_duplicates: bool,
}
persist!(Entry {
    name,
    version,
    source,
    checksum,
    revision,
    dir,
    parents,
    before,
    wildcards,
    constraints,
    member,
    scan,
    vet,
    excluded,
    skip_license,
    skip_duplicates
});

pub(super) struct Coverage;

fn invalid(why: String) -> Failure {
    vec![Diagnostic::error("SR6019", why)]
}

#[derive(Clone, Copy)]
struct Edge<'a> {
    child: usize,
    role: DepClass,
    /// The entry of the manifest. A lock can hold an edge that no entry explains.
    dep: Option<&'a Dep>,
    /// The first active feature that adds an optional entry.
    feature: Option<Sym>,
    /// Whether the graph of the policy has it. A lock also holds the dependencies below `cfg(any())`, and a lock of Cargo
    /// those that only a weak feature names.
    built: bool,
    /// Whether a target of the policy has it too, and the policy does not leave out its class.
    selected: bool,
}

struct Item {
    entry: Entry,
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
                if self.items[id].entry.checksum != checksum {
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
                        checksum,
                        revision,
                        parents: Vec::new(),
                        before: None,
                        wildcards: Vec::new(),
                        constraints: Vec::new(),
                        member: false,
                        scan: None,
                        vet: None,
                        excluded: false,
                        skip_license: false,
                        skip_duplicates: false,
                    },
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
            let dir = match &source {
                Source::Path(path) => {
                    locals.insert((name.clone(), r.version.clone()), path.clone());
                    path.clone()
                }
                // The lock that an import writes omits the directory. Only the receipt of the tree can locate it.
                Source::Git { .. } if r.dir.is_none() => String::new(),
                _ => {
                    store::locked_source(r)
                        .ok_or_else(|| invalid(format!("no immutable source for {}", r.identity)))?
                        .1
                }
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
            let children = deps.iter().filter_map(|dep| by_id.get(dep.as_str()).copied());
            self.items[id].children.extend(children);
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
            let mut version = &r.version;
            let (source, revision) = if let Some(s) = resolve::cargo_source(r, registries) {
                s
            } else if let Some(index) = r
                .source
                .as_deref()
                .and_then(|s| s.strip_prefix("registry+").or_else(|| s.strip_prefix("sparse+")))
            {
                (Source::Registry(index.into()), None)
            } else if r.source.is_none() {
                // The lock can name an older version than the manifest. Cargo then takes the one package of that name.
                let named: Vec<_> = (locals.iter()).filter(|((name, _), _)| *name == r.name).collect();
                let found = match named[..] {
                    [only] => Some(only),
                    _ => named.into_iter().find(|((_, version), _)| *version == r.version),
                };
                let ((_, held), dir) = found.ok_or_else(|| {
                    invalid(format!(
                        "Cargo.lock does not locate the manifest for {} {}",
                        r.name, r.version
                    ))
                })?;
                version = held;
                (Source::Path(dir.clone()), None)
            } else {
                return Err(invalid(format!("unknown source for {} {}", r.name, r.version)));
            };
            ids.push(self.insert(
                r.name.clone(),
                version.clone(),
                source,
                revision,
                r.checksum,
                String::new(),
            )?);
        }
        for (id, children) in ids.iter().zip(lock::cargo::edges(cargo)) {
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
                    let checksum = e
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
                    let rev = e
                        .revision
                        .as_deref()
                        .and_then(Revision::parse)
                        .ok_or_else(|| invalid(format!("missing Git revision for {}", e.name)))?;
                    if git.insert(rev) {
                        let dir = (!e.dir.is_empty()).then(|| e.dir.clone());
                        wanted.revisions.push((dir, url.clone(), rev));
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
                && let Some(rev) = &e.revision
            {
                let tree = store::git_dir(rev);
                let missing = || invalid(format!("missing Git tree for {}", e.name));
                let store = store::Store::new(cx.store().ok_or_else(missing)?.to_path_buf());
                let receipt = cx
                    .read(&store.receipt_path(&tree))
                    .await?
                    .and_then(|bytes| store::git_receipt(&bytes))
                    .filter(|r| &r.revision == rev)
                    .ok_or_else(missing)?;
                let (_, dir, _) = receipt
                    .packages
                    .iter()
                    .find(|(name, _, _)| name == &e.name)
                    .ok_or_else(|| invalid(format!("missing Git package {}", e.name)))?;
                e.dir = if dir.is_empty() { tree } else { format!("{tree}/{dir}") };
                cx.get::<source::Acquired>(&e.dir).await?;
            }
        }
        Ok(())
    }

    /// The dependencies of each package. A lock names a package one time, also when an optional entry and one below
    /// `cfg(any())` ask for it, so only the features tell whether a build has it. A member has each of its features.
    fn edges<'a>(
        &self,
        packages: &'a [Option<Value<Package>>],
        policy: &project::supply::Supply,
        targets: &[toolchain::Facts],
        names: &Interner,
    ) -> Vec<Vec<Edge<'a>>> {
        let mut edges = vec![Vec::new(); packages.len()];
        for (id, package) in packages.iter().enumerate() {
            let Some(package) = package else { continue };
            let (item, edges) = (&self.items[id], &mut edges[id]);
            // Cargo locks the test dependencies of a member alone.
            for dep in (package.deps.iter()).filter(|dep| item.entry.member || dep.class != DepClass::Test) {
                let (name, req) = match &dep.target {
                    project::Target::Member(id) => (names.text(*id), None),
                    project::Target::External(req) => (names.text(req.name), req.version.as_ref()),
                    project::Target::Crate(_) => continue,
                };
                let when = dep.spec().condition();
                let selected = when.is_none_or(|when| project::supply::judges(targets, when))
                    && !(policy.exclude_dev && dep.class == DepClass::Test);
                let built = selected || !policy.graph_filter() && when.is_none_or(|when| !when.never());
                edges.extend(item.children.iter().filter_map(|&child| {
                    let e = &self.items[child].entry;
                    (e.name == name && req.is_none_or(|r| r.matches(&e.version))).then_some(Edge {
                        child,
                        role: dep.class,
                        dep: Some(dep),
                        feature: None,
                        built,
                        selected,
                    })
                }));
            }
            for &child in &item.children {
                if !edges.iter().any(|edge| edge.child == child) {
                    edges.push(Edge {
                        child,
                        role: DepClass::Normal,
                        dep: None,
                        feature: None,
                        built: true,
                        selected: true,
                    });
                }
            }
        }
        // The features that each package has, once an edge leads to it.
        let mut on: Vec<Option<BTreeSet<&str>>> = vec![None; packages.len()];
        let mut pending = BTreeSet::new();
        for (id, package) in packages.iter().enumerate() {
            if let Some(package) = package.as_ref().filter(|_| self.items[id].entry.member) {
                on[id] = Some(
                    package
                        .features
                        .iter()
                        .map(|feature| names.text(feature.name))
                        .collect(),
                );
                pending.insert(id);
            }
        }
        let mut added = vec![Vec::new(); packages.len()];
        // A package enters again only with a new feature.
        while let Some(id) = pending.pop_first() {
            let (Some(package), Some(features)) = (&packages[id], &mut on[id]) else {
                continue;
            };
            added[id] = turn_on(package, features, names);
            for edge in edges[id].iter().filter(|edge| edge.built && edge.on(&added[id], names)) {
                let held = on[edge.child].as_ref().map(BTreeSet::len);
                let features = on[edge.child].get_or_insert_default();
                if let Some(dep) = edge.dep {
                    let spec = dep.spec();
                    features.extend(spec.features.iter().map(|&feature| names.text(feature)));
                    features.extend(spec.default_features.then_some("default"));
                    features.extend(added[id].iter().filter_map(|entry| match *entry {
                        project::Entry::Weak(name, feature) if name == names.text(dep.name) => Some(feature),
                        _ => None,
                    }));
                }
                if held != Some(features.len()) {
                    pending.insert(edge.child);
                }
            }
        }
        for (id, edges) in edges.iter_mut().enumerate() {
            for edge in edges {
                let active = edge.on(&added[id], names);
                (edge.built, edge.selected) = (edge.built && active, edge.selected && active);
                if let (Some(dep), Some(package), Some(on)) =
                    (edge.dep.filter(|dep| dep.spec().optional), &packages[id], &on[id])
                {
                    let adds = |entry| entry == project::Entry::Dep(names.text(dep.name));
                    edge.feature = (package.features.iter())
                        .find(|feature| on.contains(names.text(feature.name)) && feature.entries(names).any(adds))
                        .map(|feature| feature.name);
                }
            }
        }
        edges
    }

    /// Marks each package outside the graph that the policy judges, and gives the parents of each package. A package in
    /// that graph has only the parents that the graph holds.
    fn filter(
        &mut self,
        names: &Interner,
        edges: &[Vec<Edge<'_>>],
        roots: &[bool],
        policy: &project::supply::Supply,
        unpublished: &BTreeSet<usize>,
    ) -> Vec<BTreeSet<String>> {
        let entry = |id: usize| &self.items[id].entry;
        let reachable = |follows: &dyn Fn(&Edge<'_>) -> bool| {
            // A locked package that no other one names is required too.
            let root = |id: usize| (entry(id).member || roots[id]) && !unpublished.contains(&id) && !entry(id).excluded;
            let mut queue: Vec<usize> = (0..edges.len()).filter(|&id| root(id)).collect();
            let mut before = vec![None; edges.len()];
            for &root in &queue {
                before[root] = Some((root, None));
            }
            // Each package enters the queue once, even in a development cycle.
            let mut at = 0;
            while let Some(&parent) = queue.get(at) {
                at += 1;
                for edge in &edges[parent] {
                    if before[edge.child].is_none() && !entry(edge.child).excluded && follows(edge) {
                        before[edge.child] = Some((parent, edge.feature));
                        queue.push(edge.child);
                    }
                }
            }
            before
        };
        // A second path can keep an excluded root or one of its dependencies in scope.
        let scope = reachable(&|edge| edge.built);
        let without = |classes: &[DepClass]| reachable(&|edge| !classes.contains(&edge.role) && edge.selected);
        let shipped = without(&[DepClass::Test, DepClass::Build]);
        let normal = without(&[DepClass::Test]);
        let runtime = policy.license_exclude_build.then(|| without(&[DepClass::Build]));
        let mut parents = vec![BTreeSet::new(); edges.len()];
        for (parent, edges) in edges.iter().enumerate() {
            for edge in edges {
                if scope[edge.child].is_none() || scope[parent].is_some() && edge.built {
                    parents[edge.child].insert(entry(parent).name.clone());
                }
            }
        }
        for (i, item) in self.items.iter_mut().enumerate() {
            item.entry.excluded |= scope[i].is_none();
            item.entry.before = (shipped[i].or(normal[i]).or(scope[i]))
                .filter(|&(before, _)| before != i)
                .map(|(before, feature)| (before, feature.map(|feature| names.text(feature).to_owned())));
            let dev_only = normal[i].is_none();
            item.entry.skip_duplicates |= policy.duplicates_exclude_dev && dev_only;
            item.entry.skip_license =
                (policy.license_exclude_dev && dev_only) || runtime.as_ref().is_some_and(|reach| reach[i].is_none());
        }
        parents
    }

    fn vet(
        &mut self,
        edges: &[Vec<Edge<'_>>],
        roots: &[bool],
        audits: &crate::format::vet::Audits,
    ) -> Result<(), Failure> {
        use crate::format::vet::{DEPLOY, Origin, RUN};
        let mut required = vec![None; self.items.len()];
        let mut pending = BTreeSet::new();
        let policies: Vec<_> = self
            .items
            .iter()
            .map(|i| audits.policy(&i.entry.name, &i.entry.version))
            .collect();
        // Seed the roots and all workspace dev edges. A package can gain at most 64 criteria.
        for (i, item) in self.items.iter().enumerate() {
            if roots[i] || item.entry.member {
                pending.insert(i);
            }
            if roots[i] {
                required[i] = Some(DEPLOY)
            }
        }
        while let Some(id) = pending.pop_first() {
            let policy = policies[id];
            for &Edge { child, role, .. } in &edges[id] {
                let criteria = if role == DepClass::Test {
                    policy.and_then(|p| p.dev).unwrap_or(RUN)
                } else if let Some(mask) = policy.and_then(|p| p.criteria).or(required[id]) {
                    mask
                } else {
                    continue;
                };
                let next = policy
                    .and_then(|p| p.overrides.get(&self.items[child].entry.name))
                    .copied()
                    .unwrap_or(criteria);
                if required[child].is_none_or(|held| next & !held != 0) {
                    required[child] = Some(required[child].unwrap_or_default() | next);
                    pending.insert(child);
                }
            }
        }
        for (i, item) in self.items.iter_mut().enumerate() {
            let entry = &mut item.entry;
            let origin = match &entry.source {
                Source::Path(_) if !policies[i].is_some_and(|p| p.registry) => continue,
                Source::Path(_) => Origin::Local,
                Source::Registry(name) if name.as_ref() == source::CRATES_IO => Origin::Published,
                Source::Git { .. } if policies[i].is_some_and(|p| p.registry) => {
                    let revision = entry
                        .revision
                        .as_deref()
                        .and_then(Revision::parse)
                        .ok_or_else(|| invalid(format!("missing Git revision for {}", entry.name)))?;
                    Origin::Git(revision)
                }
                _ => {
                    entry.vet = Some((false, "Cargo Vet has no verified review for this origin".into()));
                    continue;
                }
            };
            if !matches!(origin, Origin::Local) && policies[i].is_some_and(|p| p.criteria.is_some() || p.dev.is_some())
            {
                return Err(vec![Diagnostic::error(
                    "SR6023",
                    format!("set criteria for `{}` on its parent", entry.name),
                )]);
            }
            let mask = required[i].unwrap_or(DEPLOY);
            entry.vet = match audits.check(&entry.name, &entry.version, origin, mask) {
                Ok(false) => None,
                Ok(true) => Some((true, "a Cargo Vet exemption supplies missing audit coverage".into())),
                Err(why) => Some((false, why)),
            };
        }
        Ok(())
    }

    async fn finish(
        mut self,
        cx: &mut Cx<'_>,
        root: &Root,
        policy: &project::supply::Supply,
        registries: &[(String, String)],
    ) -> Result<Vec<Entry>, Failure> {
        for item in &mut self.items {
            item.children.sort_unstable();
            item.children.dedup();
        }
        let wildcards = policy.wildcards.as_deref().is_some_and(|level| level != "allow");
        let patches = policy.check_patches();
        let selection = cx.get::<project::Selected>(root).await?;
        let targets = policy.judged(cx, &super::compiler(&selection), Some(root)).await?;
        let mut packages = vec![None; self.items.len()];
        let mut unpublished = BTreeSet::new();
        let mut scripts = BTreeMap::new();
        for i in 0..self.items.len() {
            let item = &mut self.items[i];
            let e = &item.entry;
            item.entry.excluded = policy.graph_exclude.iter().any(|(name, v, url)| {
                if &e.name != name || v.as_ref().is_some_and(|value| value != &e.version) {
                    return false;
                }
                match (&e.source, url) {
                    (Source::Registry(id), None) => id.as_ref() == source::CRATES_IO,
                    (Source::Registry(id), Some(url)) => {
                        if id.as_ref() == source::CRATES_IO {
                            url == "https://github.com/rust-lang/crates.io-index"
                        } else {
                            project::registry(registries, id).trim_start_matches("sparse+") == url
                        }
                    }
                    (Source::Git { url: git, .. }, Some(url)) => git == url,
                    (Source::Git { .. }, None) => false,
                    (Source::Path(_), None) => true,
                    (Source::Path(dir), Some(url)) => url
                        .strip_prefix("file://")
                        .is_some_and(|path| root.dir.join(dir) == std::path::Path::new(path)),
                }
            });
            if policy.scan.is_none() && item.children.is_empty() && !(policy.exclude_unpublished && item.entry.member) {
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
            if policy.scan.is_some() {
                for unit in &package.crates {
                    if unit.kind == project::CrateKind::Build {
                        scripts.insert(i, Some(cx.names().read().text(unit.path).to_owned()));
                    } else if unit.kind == project::CrateKind::ProcMacro {
                        scripts.entry(i).or_insert(None);
                    }
                }
            }
            if e.member && policy.exclude_unpublished && package.publish.as_ref().is_some_and(Vec::is_empty) {
                unpublished.insert(i);
            }
            packages[i] = Some(package);
        }
        let edges = {
            let names = cx.names().read();
            let edges = self.edges(&packages, policy, &targets, &names);
            for (i, edge) in edges
                .iter()
                .enumerate()
                .flat_map(|(i, edges)| edges.iter().map(move |edge| (i, edge)))
            {
                let (Some(dep), Some(package)) = (edge.dep.filter(|_| edge.selected), &packages[i]) else {
                    continue;
                };
                let e = &mut self.items[edge.child].entry;
                if patches
                    && let project::Target::External(req) = &dep.target
                    && let Some(req) = &req.version
                    && matches!(e.source, Source::Registry(_))
                    && (policy.exceptions.iter()).any(|ex| ex.package == "*" || ex.package == e.name)
                {
                    e.constraints.push(req.clone());
                }
                let e = &mut self.items[i].entry;
                if wildcards
                    && !matches!(e.source, Source::Git { .. })
                    && super::wildcard_target(dep, package, policy).is_some()
                {
                    e.wildcards.push(names.text(dep.name).to_owned());
                }
            }
            edges
        };
        let mut roots = vec![true; edges.len()];
        for edge in edges.iter().flatten() {
            roots[edge.child] = false;
        }
        if policy.cargo_vet {
            let audits = project::import::vet(cx, &root.dir)
                .await?
                .map_err(|why| vec![Diagnostic::error("SR6023", why)])?;
            self.vet(&edges, &roots, &audits)?;
        }
        let parents = self.filter(&cx.names().read(), &edges, &roots, policy, &unpublished);
        if let Some(scan) = &policy.scan {
            let mut pending: Vec<_> = scripts.keys().copied().collect();
            let mut seen = vec![false; self.items.len()];
            // Each selected package extends the scan at most once.
            while let Some(id) = pending.pop() {
                let e = &mut self.items[id].entry;
                if e.excluded || std::mem::replace(&mut seen[id], true) {
                    continue;
                }
                if scan.dependencies {
                    pending.extend(edges[id].iter().filter(|edge| edge.selected).map(|edge| edge.child));
                }
                if !e.member || policy.build_scripts_workspace {
                    e.scan = Some(scan::files(cx, root, e, scan, scripts.get(&id).and_then(Option::as_deref)).await?);
                }
            }
        }
        // A Cargo lock includes dependencies for every target. Only declared target edges can extend a subtree waiver.
        let skipped = super::exempt(
            &policy.skip_duplicates,
            self.items
                .iter()
                .map(|i| (i.entry.name.as_str(), Some(&i.entry.version))),
            |i| edges[i].iter().filter(|edge| edge.selected).map(|edge| edge.child),
        );
        Ok(self
            .items
            .into_iter()
            .zip(parents)
            .enumerate()
            .map(|(i, (item, parents))| Entry {
                parents: parents.into_iter().collect(),
                skip_duplicates: item.entry.skip_duplicates || skipped.contains(&i),
                ..item.entry
            })
            .collect())
    }
}

impl Edge<'_> {
    /// Whether the entries `added` of the features of its package turn it on.
    fn on(&self, added: &[project::Entry<&str>], names: &Interner) -> bool {
        self.dep
            .is_none_or(|dep| !dep.spec().optional || added.contains(&project::Entry::Dep(names.text(dep.name))))
    }
}

/// Adds the features of `package` that the features `on` turn on, and gives the entries of each one.
fn turn_on<'a>(package: &Package, on: &mut BTreeSet<&'a str>, names: &'a Interner) -> Vec<project::Entry<&'a str>> {
    use project::Entry::{Dep, Feature, Implied};
    // Each round but the last adds a feature.
    loop {
        let entries: Vec<_> = (package.features.iter())
            .filter(|feature| on.contains(names.text(feature.name)))
            .flat_map(|feature| feature.entries(names))
            .collect();
        let optional = |name| (package.deps.iter()).any(|dep| dep.spec().optional && names.text(dep.name) == name);
        let held = on.len();
        on.extend(entries.iter().filter_map(|entry| match *entry {
            Feature(name) => Some(name),
            Implied(name) if !optional(name) || entries.contains(&Dep(name)) => Some(name),
            _ => None,
        }));
        if on.len() == held {
            return entries;
        }
    }
}

/// Cargo records a local package by name and version alone. Follow only declared paths to the names of
/// missing identities. Each new identity can extend the search once, even for a cycle of dev dependencies.
async fn cargo_paths(
    cx: &mut Cx<'_>,
    root: &Root,
    cargo: &[lock::cargo::Locked],
    locals: &mut BTreeMap<(String, Version), String>,
    (outline, workspace): (&project::Outline, usize),
) -> Result<(), Failure> {
    let missing: BTreeSet<_> = cargo
        .iter()
        .filter(|p| p.source.is_none() && !locals.contains_key(&(p.name.clone(), p.version.clone())))
        .map(|p| p.name.as_str())
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut pending = BTreeSet::new();
    let paths = |cx: &Cx<'_>, package: &project::Package, pending: &mut BTreeSet<String>| {
        let interner = cx.names().read();
        for dep in &package.deps {
            if let project::Target::External(req) = &dep.target
                && let Source::Path(path) = &req.source
                && missing.contains(interner.text(req.name))
            {
                pending.insert(path.clone());
            }
        }
    };
    for patch in &outline.settings.patches {
        if let Source::Path(path) = &patch.source
            && patch.domain.as_ref().is_none_or(|name| {
                outline
                    .domains
                    .iter()
                    .enumerate()
                    .any(|(i, d)| d.name == *name && outline.workspace(i) == workspace)
            })
            && missing.contains(patch.name.as_str())
        {
            pending.insert(path.clone());
        }
    }
    let members = outline.members(workspace);
    for dir in members.iter() {
        let package = cx.get::<project::Resolve>(&(root.clone(), dir.to_path_buf())).await?;
        paths(cx, &package, &mut pending);
    }
    // A local package of the native lock can name one that only a weak feature turns on.
    for dir in locals.values().map(std::path::Path::new) {
        if !members.iter().any(|member| member == dir) {
            let key = (root.dir.clone(), dir.to_path_buf());
            let package = cx.get::<project::Dependency>(&key).await?;
            paths(cx, &package, &mut pending);
        }
    }
    while let Some(dir) = pending.pop_first() {
        let package = cx
            .get::<project::Dependency>(&(root.dir.clone(), dir.clone().into()))
            .await?;
        let name = cx.names().read().text(package.name).to_owned();
        let version = package
            .version
            .as_deref()
            .cloned()
            .unwrap_or_else(|| Version::new(0, 0, 0));
        if !missing.contains(name.as_str()) {
            continue;
        }
        match locals.entry((name, version)) {
            btree_map::Entry::Vacant(slot) => {
                slot.insert(dir);
                paths(cx, &package, &mut pending);
            }
            btree_map::Entry::Occupied(slot) if *slot.get() != dir => {
                return Err(invalid(format!(
                    "two directories for {} {}",
                    slot.key().0,
                    slot.key().1
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

impl Query for Coverage {
    const NAME: &'static str = "SupplyLockCoverage";
    type Key = Root;
    type Value = Vec<Entry>;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Vec<Entry>, Failure> {
        let outline = cx.get::<project::Load>(root).await?;
        let mut graph = Graph::default();
        // Cargo omits path directories. Equal names and versions can denote different paths in different workspaces.
        let mut locals = vec![BTreeMap::new(); outline.domains.len()];
        let mut members = BTreeMap::new();
        for (dir, &domain) in outline.packages.iter().zip(&outline.package_domains) {
            let p = cx.get::<project::Resolve>(&(root.clone(), dir.to_path_buf())).await?;
            let name = cx.names().read().text(p.name).to_owned();
            let version = p.version.as_deref().cloned().unwrap_or_else(|| Version::new(0, 0, 0));
            let dir = dir.to_string_lossy().into_owned();
            locals[outline.workspace(domain)].insert((name.clone(), version.clone()), dir.clone());
            let id = graph.insert(name.clone(), version, Source::Path(dir.clone()), None, None, dir)?;
            graph.items[id].entry.member = true;
            members.insert(name, id);
        }
        // The native lock names no edge between two members.
        for dir in outline.packages.iter() {
            let p = cx.get::<project::Resolve>(&(root.clone(), dir.to_path_buf())).await?;
            let names = cx.names().read();
            let deps = p.deps.iter().filter_map(|dep| match &dep.target {
                project::Target::Member(id) => members.get(names.text(*id)).copied(),
                _ => None,
            });
            graph.items[members[names.text(p.name)]].children.extend(deps);
        }
        for (index, domain) in outline.domains.iter().enumerate() {
            let lock = cx.get::<resolve::Audited>(&(root.clone(), index)).await?;
            let paths = &mut locals[outline.workspace(index)];
            graph.native(&lock.packages, &lock.members, paths, &members)?;
            // Cargo has no separate solutions for older Rust versions.
            if !lock.solutions.is_empty()
                && (project::import::native_policy(cx, root, &outline.settings).await?
                    || cx.read(&root.dir.join(domain.cargo_lock())).await?.is_none())
            {
                for (_, records) in &lock.solutions {
                    graph.native(records, &lock.members, paths, &members)?;
                }
            }
        }
        for (workspace, file) in outline.cargo_locks() {
            let Some(bytes) = cx.read(&root.dir.join(&file)).await? else {
                continue;
            };
            let cargo =
                lock::cargo::read(&bytes).map_err(|e| invalid(format!("cannot check {file}: {}", e.message)))?;
            let paths = &mut locals[workspace];
            cargo_paths(cx, root, &cargo, paths, (&outline, workspace)).await?;
            graph.cargo(&cargo, paths, &outline.settings.registries)?;
        }
        // Each project tool has a solution of its own, so its versions duplicate none of the project.
        let own = graph.items.len();
        for tool in &cx.get::<resolve::Audited>(&(root.clone(), 0)).await?.tools {
            graph.native(&tool.packages, &[], &mut BTreeMap::new(), &members)?;
        }
        for item in &mut graph.items[own..] {
            item.entry.skip_duplicates = true;
        }
        graph.acquire(cx, root).await?;
        let default = project::supply::Supply::default();
        graph
            .finish(
                cx,
                root,
                outline.settings.supply.as_deref().unwrap_or(&default),
                &outline.settings.registries,
            )
            .await
    }
}
