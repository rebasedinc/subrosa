//! `sr why package`: why a package is in the lock of a domain, and why it has its version.

use std::sync::Arc;

use super::{
    Prefer, Request, Solution,
    lock::{Locked, bounded, explain, file, held, holds, identity_of, service, solve},
    validate::want,
};
use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, Query, inputs::Drift},
    format::{semver::Version, state::persist},
    project::{self, DepClass, Root},
};

/// At most this many paths from a member to a package.
const PATHS: usize = 8;

/// Why one record of a lock is there, and why it has its version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Why {
    /// The lock file.
    pub file: String,
    /// The identity of the record.
    pub identity: String,
    /// Its version.
    pub version: Version,
    /// Each shortest path from a member to it, at most 8, as the name and the version of each package. A path that only a
    /// test has, or no build, is there when no other one exists.
    pub paths: Vec<Vec<String>>,
    /// Each requirement on it: the key of a manifest, or the requirement of a dependent version.
    pub required: Vec<String>,
    /// Why it has its version, and not a newer one.
    pub reasons: Vec<String>,
}

/// The [`Why`] for each `name` record in one domain lock. Keyed by root, domain index, and package name. It reads
/// `Drift`, so each run asks again.
#[derive(Debug)]
pub struct Explained;

impl Query for Explained {
    const NAME: &'static str = "Explained";
    type Key = (Root, usize, String);
    type Value = Vec<Why>;

    async fn compute(cx: &mut Cx<'_>, (root, domain, name): &(Root, usize, String)) -> Result<Vec<Why>, Failure> {
        let outline = cx.get::<project::Load>(root).await?;
        let file = file(*domain, &outline.domains[*domain].name);
        cx.get::<Drift>(&root.native().join(&file)).await?;
        let lock = cx.get::<Locked>(&(root.clone(), *domain)).await?;
        let external = holds(&lock, name);
        if !external && lock.patch_use.is_empty() {
            return Ok(Vec::new());
        }
        let request = cx.get::<Request>(&(root.clone(), *domain)).await?;
        let mut whys = Vec::new();
        let bindings = request
            .patches
            .iter()
            .filter(|patch| patch.name == *name)
            .filter_map(|patch| {
                let at = lock
                    .patch_use
                    .binary_search_by(|(key, _)| key.as_str().cmp(patch.key()))
                    .ok()?;
                let (key, edge) = &lock.patch_use[at];
                Some((patch, format!("subrosa.toml `patch.{key}` – {edge}")))
            });
        // A member binding has no external record. Its validated lock evidence needs no index read.
        let mut replacements = Vec::new();
        for (patch, reason) in bindings {
            if let Some(member) = request.patch_member(patch) {
                whys.push(Why {
                    file: file.clone(),
                    identity: format!("{name} (member)"),
                    version: member.version.clone().unwrap_or_else(|| Version::new(0, 0, 0)),
                    paths: vec![vec![name.clone()]],
                    required: Vec::new(),
                    reasons: vec![reason],
                });
            } else {
                replacements.push((&patch.source, reason));
            }
        }
        if !external {
            return Ok(whys);
        }
        let selected = cx.get::<project::Selected>(root).await?;
        let own = outline.own(*domain);
        let named = cx.get::<project::NamedCompiler>(&(root.clone(), own)).await?;
        let default = bounded(&request, (*named).as_ref().unwrap_or(&selected).release());
        // Each version of the lock pinned gives the lock again, with the requirement of each edge.
        let (mut pinned, mut kept) = (Prefer::default(), Prefer::default());
        for package in &lock.packages {
            if let Some((held, _, source)) = identity_of(&package.identity) {
                let held = cx.intern(&held)?;
                pinned.pin(source.clone(), held, package.version.clone());
                kept.insert(source, held, package.version.clone());
            }
        }
        let (mut metadata, now) = service(cx, root, &outline.members(*domain), &outline.settings.registries);
        let (outcome, ..) = solve(cx, &mut metadata, &default, Arc::new(pinned), now).await?;
        let solution = outcome.map_err(|_| {
            let message = format!("internal error: `{file}` does not solve with its own versions");
            vec![Diagnostic::error("SR9001", message)]
        })?;
        for (record, selected) in solution.records().iter().enumerate() {
            let candidate = selected.candidate();
            if cx.names().read().text(candidate.name) != name {
                continue;
            }
            let mut why = graph(&default, &cx.names().read(), &solution, record);
            why.file.clone_from(&file);
            why.reasons.extend(
                replacements
                    .iter()
                    .filter(|(source, _)| **source == candidate.source)
                    .map(|(_, reason)| reason.clone()),
            );
            let versions = selected.versions();
            let bucket = candidate.version.compat_bucket();
            let filtered = default.filter(&cx.names().read(), versions, now, &Prefer::default());
            let newest = filtered.ok().and_then(|filtered| {
                versions
                    .iter()
                    .zip(filtered.kept)
                    .filter(|(candidate, kept)| *kept && candidate.version.compat_bucket() == bucket)
                    .map(|(candidate, _)| &candidate.version)
                    .max()
            });
            match newest {
                Some(newest) if newest > &candidate.version => {
                    // Why not the newest: a solve with it pinned, and the other versions of the lock preferred.
                    let mut wanted = kept.clone();
                    wanted.pin(candidate.source.clone(), candidate.name, newest.clone());
                    let wanted = Arc::new(wanted);
                    let (outcome, ..) = solve(cx, &mut metadata, &default, Arc::clone(&wanted), now).await?;
                    match outcome {
                        Ok(_) => why.reasons.push(format!(
                            "the lock keeps `{}`, and `sr update {name}` takes `{newest}`",
                            candidate.version
                        )),
                        Err(conflict) => {
                            let explanation = explain(cx, &mut metadata, &default, wanted, now, conflict).await?;
                            why.reasons.push(format!("newer `{newest}` does not solve:"));
                            why.reasons
                                .extend(explanation.lines.into_iter().filter(|line| !line.is_empty()));
                            why.reasons
                                .extend(explanation.fixes.into_iter().map(|fix| format!("to take it, {fix}")));
                        }
                    }
                }
                _ => why.reasons.push(format!(
                    "`{}` is the newest version of `{name} {bucket}.x` that the filters keep",
                    candidate.version
                )),
            }
            why.reasons.extend(held(
                &default,
                (&cx.names().read(), now, &Prefer::default()),
                versions,
                &candidate.version,
            ));
            let release = (versions.iter())
                .filter(|version| version.version.pre.is_empty() && version.version.compat_bucket() > bucket)
                .map(|version| &version.version)
                .max();
            if let Some(release) = release {
                why.reasons.push(format!(
                    "the newest release is `{release}`, and no requirement on `{name}` takes it"
                ));
            }
            whys.push(why);
        }
        metadata.end(cx.runtime(), solution).await;
        Ok(whys)
    }
}

/// Where a record of a solution comes from: a requirement of the request, or an edge of another record.
#[derive(Clone, Copy)]
enum From {
    Requirement(usize),
    Edge(usize, u32),
}

/// The paths and the requirements of record `target` of `solution`, a solve of `request`.
fn graph(request: &super::ResolveRequest, names: &crate::model::Interner, solution: &Solution, target: usize) -> Why {
    let records = solution.records();
    let mut from: Vec<Vec<From>> = vec![Vec::new(); records.len()];
    for (requirement, &record) in solution.requirements().iter().enumerate() {
        if let Some(record) = record {
            from[record as usize].push(From::Requirement(requirement));
        }
    }
    for (at, record) in records.iter().enumerate() {
        for &(edge, to) in record.edges() {
            from[to as usize].push(From::Edge(at, edge));
        }
    }
    let dep = |came: From| match came {
        From::Requirement(requirement) => &request.requirements[requirement].dep,
        From::Edge(at, edge) => &records[at].candidate().deps[edge as usize],
    };
    let shipped = |came: From| {
        let dep = dep(came);
        dep.class != DepClass::Test && dep.spec().condition().is_none_or(|when| !when.never())
    };
    // The distance of each record from a member, through the requirements and the edges that `takes` takes.
    let reach = |takes: &dyn Fn(From) -> bool| {
        let mut distance = vec![usize::MAX; records.len()];
        let mut next: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
        for (requirement, &record) in solution.requirements().iter().enumerate() {
            if let Some(record) = record
                && distance[record as usize] == usize::MAX
                && takes(From::Requirement(requirement))
            {
                distance[record as usize] = 1;
                next.push_back(record as usize);
            }
        }
        while let Some(at) = next.pop_front() {
            for &(edge, to) in records[at].edges() {
                if distance[to as usize] == usize::MAX && takes(From::Edge(at, edge)) {
                    distance[to as usize] = distance[at] + 1;
                    next.push_back(to as usize);
                }
            }
        }
        distance
    };
    // A path that only a test has, or no build, explains the record only when no other one does.
    let mut takes: &dyn Fn(From) -> bool = &shipped;
    let mut distance = reach(takes);
    if distance[target] == usize::MAX {
        takes = &|_| true;
        distance = reach(takes);
    }
    let shown = |at: usize| {
        let candidate = records[at].candidate();
        format!("{} {}", names.text(candidate.name), candidate.version)
    };
    let member = |requirement: usize| {
        let member = request.requirements[requirement].member as usize;
        names.text(request.roots[member].name).to_owned()
    };
    // Each shortest path, walked back from the target.
    let mut paths = Vec::new();
    let mut pending = vec![(target, vec![shown(target)])];
    while let Some((at, path)) = pending.pop() {
        for &came in from[at].iter().filter(|&&came| takes(came)) {
            match came {
                From::Requirement(requirement) if distance[at] == 1 => {
                    let mut whole = vec![member(requirement)];
                    whole.extend(path.iter().rev().cloned());
                    if !paths.contains(&whole) {
                        paths.push(whole);
                    }
                }
                From::Edge(dependent, _) if distance[dependent] + 1 == distance[at] => {
                    let mut longer = path.clone();
                    longer.push(shown(dependent));
                    pending.push((dependent, longer));
                }
                _ => {}
            }
        }
        if paths.len() >= PATHS {
            break;
        }
    }
    paths.truncate(PATHS);
    paths.sort();
    let target_name = names.text(records[target].candidate().name).to_owned();
    let mut required = Vec::new();
    for &came in &from[target] {
        let text = match came {
            From::Requirement(requirement) => {
                let wanted = want(dep(came)).and_then(|(_, _, wanted, ..)| wanted.map(ToString::to_string));
                let super::Key { manifest, path } = &request.requirements[requirement].id;
                format!(
                    "`{manifest}` requires `{target_name} {}` at `{path}`",
                    wanted.unwrap_or_else(|| "*".to_owned())
                )
            }
            From::Edge(dependent, _) => {
                let wanted = want(dep(came)).and_then(|(_, _, wanted, ..)| wanted.map(ToString::to_string));
                format!(
                    "`{}` requires `{target_name} {}`",
                    shown(dependent),
                    wanted.unwrap_or_else(|| "*".to_owned())
                )
            }
        };
        if !required.contains(&text) {
            required.push(text);
        }
    }
    let candidate = records[target].candidate();
    Why {
        file: String::new(),
        identity: super::lock::identity(&candidate.source, &target_name, candidate.version.compat_bucket()),
        version: candidate.version.clone(),
        paths,
        required,
        reasons: Vec::new(),
    }
}

persist!(Why {
    file,
    identity,
    version,
    paths,
    required,
    reasons
});
