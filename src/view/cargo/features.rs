//! Cargo metadata reports feature unification across the workspace and across target conditions.
//! The lock supplies package identities. This projection never selects package versions.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{Dep, Lookup, Package, View, bound, cargo_edge};
use crate::project::Entry;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(super) all: bool,
    pub(super) no_default: bool,
    pub(super) names: BTreeSet<String>,
}

impl Selection {
    /// Cargo checks feature syntax even when the caller requests only declarations.
    pub(super) fn extend(&mut self, list: &str) -> Result<(), String> {
        for name in list
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|name| !name.is_empty())
        {
            if name.starts_with("dep:") || name.split_once('/').is_some_and(|(_, rest)| rest.contains('/')) {
                return Err(format!("invalid Cargo feature request `{name}`"));
            }
            self.names.insert(name.to_owned());
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Node<'v> {
    pub(super) features: BTreeSet<&'v str>,
    pub(super) edges: Vec<(&'v Dep, &'v Package)>,
    implied: BTreeSet<&'v str>,
}

pub(super) type Graph<'v> = BTreeMap<(bool, &'v str), Node<'v>>;

/// A store tree and a project member can have the same relative directory.
pub(super) fn key(package: &Package) -> (bool, &str) {
    (package.tree, &package.dir)
}

enum Step<'v> {
    Visit,
    Feature(&'v str),
    Edge(&'v Dep, Option<&'v str>),
    Implied(&'v str),
}

type Queue<'v> = VecDeque<(&'v Package, Step<'v>)>;

/// Start from every workspace member. Cargo applies CLI features to members in every working directory.
fn roots<'v>(view: &'v View, selection: &'v Selection) -> Result<Queue<'v>, String> {
    let members = || view.packages.iter().filter(|package| package.member);
    let mut queue = Queue::new();
    for package in members() {
        queue.push_back((package, Step::Visit));
        for (name, _) in &package.features {
            if selection.all || (!selection.no_default && name == "default") {
                queue.push_back((package, Step::Feature(name)));
            }
        }
    }
    for request in &selection.names {
        let qualified = request.split_once('/');
        let mut found = false;
        for package in members() {
            let feature = qualified.map_or(request.as_str(), |(_, feature)| feature);
            if qualified.is_none_or(|(owner, _)| owner == package.name) && declares(package, feature) {
                queue.push_back((package, Step::Feature(feature)));
                found = true;
            }
            if let Some((alias, feature)) = qualified {
                let dep = alias.strip_suffix('?').unwrap_or(alias);
                for edge in package
                    .deps
                    .iter()
                    .filter(|edge| applies(package, edge) && edge.name == dep)
                {
                    queue.push_back((package, Step::Edge(edge, Some(feature))));
                    if edge.optional && alias == dep && declares(package, dep) {
                        queue.push_back((package, Step::Feature(dep)));
                    }
                    found = true;
                }
            }
        }
        if !found {
            return Err(format!(
                "no workspace member or dependency has the requested feature `{request}`"
            ));
        }
    }
    Ok(queue)
}

/// Each package, declared feature, and dependency edge expands once. Forwarding visits the edge in unfiltered Cargo metadata.
pub(super) fn graph<'v>(view: &'v View, lookup: &Lookup<'v>, selection: &'v Selection) -> Result<Graph<'v>, String> {
    let mut queue = roots(view, selection)?;
    let mut graph = Graph::new();
    while let Some((package, step)) = queue.pop_front() {
        let node = graph.entry(key(package)).or_insert_with(|| {
            queue.extend(
                package
                    .deps
                    .iter()
                    .filter(|dep| applies(package, dep) && !dep.optional)
                    .map(|dep| (package, Step::Edge(dep, None))),
            );
            Node::default()
        });
        match step {
            Step::Visit => {}
            Step::Feature(name) => {
                if !node.features.insert(name) {
                    continue;
                }
                let Some((_, enables)) = package.features.iter().find(|(feature, _)| feature == name) else {
                    return Err(format!("package `{}` declares no feature `{name}`", package.name));
                };
                for item in enables {
                    match Entry::parse(item) {
                        Entry::Feature(name) => queue.push_back((package, Step::Feature(name))),
                        Entry::Implied(dep) => queue.push_back((package, Step::Implied(dep))),
                        Entry::Weak(dep, feature) => add_edges(&mut queue, package, dep, Some(feature)),
                        Entry::Dep(dep) => add_edges(&mut queue, package, dep, None),
                    }
                }
            }
            Step::Edge(dep, forward) => {
                let known = node.edges.iter().find(|(known, _)| std::ptr::eq(*known, dep));
                let target = match known {
                    Some((_, target)) => *target,
                    None => bound(view, lookup, package, dep).ok_or_else(|| {
                        let cause = format!("the view holds no package for `{}` of `{}`", dep.name, package.name);
                        if dep.optional || super::record(view, lookup, package, dep).is_some() {
                            format!("{cause}. {}", super::NEEDS_SOURCES)
                        } else {
                            cause
                        }
                    })?,
                };
                if let Some(feature) = forward {
                    queue.push_back((target, Step::Feature(feature)));
                }
                if known.is_some() {
                    continue;
                }
                node.edges.push((dep, target));
                queue.push_back((target, Step::Visit));
                if dep.default_features && declares(target, "default") {
                    queue.push_back((target, Step::Feature("default")));
                }
                queue.extend(dep.features.iter().map(|name| (target, Step::Feature(name))));
                if node.implied.contains(dep.name.as_str()) {
                    queue.push_back((package, Step::Feature(&dep.name)));
                }
            }
            Step::Implied(dep) => {
                if declares(package, dep)
                    && node.implied.insert(dep)
                    && node.edges.iter().any(|(edge, _)| edge.name == dep)
                {
                    queue.push_back((package, Step::Feature(dep)));
                }
            }
        }
    }
    Ok(graph)
}

/// Cargo includes development dependencies of workspace members only.
fn applies(package: &Package, dep: &Dep) -> bool {
    cargo_edge(dep) && (package.member || dep.class != "test")
}

/// The feature names include implicit Cargo features recorded during import.
fn declares(package: &Package, feature: &str) -> bool {
    package.features.iter().any(|(name, _)| name == feature)
}

fn add_edges<'v>(queue: &mut Queue<'v>, package: &'v Package, alias: &str, feature: Option<&'v str>) {
    queue.extend(
        package
            .deps
            .iter()
            .filter(|dep| applies(package, dep) && dep.name == alias)
            .map(|dep| (package, Step::Edge(dep, feature))),
    );
}
