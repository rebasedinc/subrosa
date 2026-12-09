//! The request of one domain.

use super::{Key, Member, Policy, Requirement, ResolveRequest, release};
use crate::{
    engine::{Cx, Failure, Query, Value},
    model::{Interner, Sym, hash::FastMap},
    project::{self, CrateKind, Dep, DepClass, Entry, Package, Root, Target},
    toolchain,
};

/// The problem of one domain, keyed by the root and the index of the domain. It reads no index and no lock. Only a
/// declared target set probes `rustc`.
#[derive(Debug)]
pub struct Request;

impl Query for Request {
    const NAME: &'static str = "Request";
    type Key = (Root, usize);
    type Value = ResolveRequest;

    async fn compute(cx: &mut Cx<'_>, (root, domain): &(Root, usize)) -> Result<ResolveRequest, Failure> {
        let outline = cx.get::<project::Load>(root).await?;
        let mut packages: Vec<Value<Package>> = Vec::new();
        for (dir, _) in (outline.packages.iter().zip(&outline.package_domains)).filter(|(_, of)| **of == *domain) {
            packages.push(cx.get::<project::Resolve>(&(root.clone(), dir.to_path_buf())).await?);
        }
        let settings = &outline.settings;
        let targets = settings
            .toolchain
            .as_ref()
            .map_or(&[][..], |toolchain| &toolchain.targets);
        let selection = cx.get::<project::Selected>(root).await?;
        let mut facts = Vec::with_capacity(targets.len());
        for target in targets {
            facts.push(
                cx.get::<toolchain::Target>(&((*selection).clone(), target.clone(), None))
                    .await?,
            );
        }
        let host = host_reachable(&packages);
        let table = match domain {
            0 => "workspace".to_owned(),
            name => format!("domains.{}", outline.domains[*name].name),
        };
        let mut denied = Vec::new();
        let mut features = Vec::new();
        if let Some(policy) = &settings.supply {
            // A scoped exception leaves the linked-context check to decide its dependents.
            let after = |package: &str, rule: &str| {
                policy
                    .exceptions
                    .iter()
                    .filter(|e| e.package == package && e.rule == rule)
                    .map(|e| e.expires)
                    .max()
                    .unwrap_or(i64::MIN)
            };
            features.extend(
                policy
                    .features
                    .iter()
                    .map(|rule| (rule.clone(), after(&rule.package, "features"))),
            );
            for rule in &policy.denied {
                denied.push(super::Denied {
                    name: cx.intern(&rule.package)?,
                    via: rule.via.iter().map(|s| cx.intern(s)).collect::<Result<Vec<_>, _>>()?,
                    version: rule.version.clone(),
                    reason: rule.reason.clone(),
                    after: after(&rule.package, "denied-package"),
                });
            }
        }
        let mut request = ResolveRequest {
            roots: Vec::with_capacity(packages.len()),
            requirements: Vec::new(),
            removed: Vec::new(),
            patches: settings.patches.clone(),
            policy: Policy {
                denied,
                features,
                duplicates: settings.duplicates.unwrap_or("deny-public"),
                min_publish_age: settings.min_publish_age.unwrap_or(7 * 86_400),
                // An entry of the invariant of unused dependencies is no input of a resolve, so no lock holds it.
                allow: (settings.allow.iter())
                    .filter(|entry| entry.rule != "unused-dependencies")
                    .cloned()
                    .collect(),
                msrv: None,
                toolchain: None,
            },
            targets: targets.to_vec(),
            registries: settings.registries.clone(),
            indexes: super::indexes(&settings.registries),
        };
        // Whether each dependency of each package names a member, which planning reads as that member.
        let mut named = Vec::with_capacity(packages.len());
        for package in &packages {
            let mut of = Vec::with_capacity(package.deps.len());
            for dep in &package.deps {
                of.push(match &dep.target {
                    Target::External(written) => {
                        project::names_member(cx, &root.dir, &outline.packages, &written.source).await?
                    }
                    _ => false,
                });
            }
            named.push(of);
        }
        // Each `[features]` entry `x/f` of a member: each feature of a root is on, so it asks for `f` of the edge `x`.
        let mut asks: Vec<(u32, Sym, String)> = Vec::new();
        let names = cx.names().read();
        for (index, package) in packages.iter().enumerate() {
            let member = super::narrow(index);
            request.roots.push(Member {
                name: package.name,
                dir: package.dir.clone(),
                links: package.links,
                rust_version: package.rust_version.as_deref().and_then(release),
                version: package.version.as_deref().cloned(),
            });
            for &entry in package.features.iter().flat_map(|feature| &feature.enables) {
                if let Entry::Weak(dep, feature) = Entry::parse(names.text(entry))
                    && let Some(dep) = names.get(dep.as_bytes())
                {
                    asks.push((member, dep, feature.to_owned()));
                }
            }
            let proc_macro = (package.crates.iter()).any(|krate| krate.kind == CrateKind::ProcMacro);
            for (dep, named) in package.deps.iter().zip(&named[index]) {
                let Target::External(written) = &dep.target else {
                    continue;
                };
                if *named {
                    continue;
                }
                let entry = entry(package, dep, &names);
                let id = if written.shared {
                    Key {
                        manifest: crate::MANIFEST.to_owned(),
                        path: format!("{table}.deps.{}", names.text(written.name)),
                    }
                } else {
                    Key {
                        manifest: project::display(&package.dir, crate::MANIFEST),
                        path: entry.clone(),
                    }
                };
                let built = dep
                    .krate
                    .is_some_and(|krate| package.crates[krate as usize].kind == CrateKind::Build);
                let target_role = !(host[index] || proc_macro || built || dep.class == DepClass::Build);
                let applies = (target_role && !facts.is_empty()).then(|| {
                    (facts.iter().enumerate())
                        .filter(|(_, facts)| {
                            (dep.spec().when.as_ref()).is_none_or(|when| facts.admits(when) != Some(false))
                        })
                        .map(|(index, _)| super::narrow(index))
                        .collect::<Vec<u32>>()
                });
                let requirement = Requirement {
                    id,
                    entry,
                    member,
                    dep: dep.clone(),
                    targets: applies,
                };
                match &requirement.targets {
                    Some(targets) if targets.is_empty() => request.removed.push(requirement),
                    _ => request.requirements.push(requirement),
                }
            }
        }
        drop(names);
        for (member, dep, feature) in asks {
            let feature = cx.intern(&feature)?;
            let edges = (request.requirements.iter_mut().chain(&mut request.removed))
                .filter(|requirement| requirement.member == member && requirement.dep.name == dep);
            for requirement in edges {
                let spec = requirement.dep.spec.get_or_insert_with(Box::default);
                if !spec.features.contains(&feature) {
                    spec.features.push(feature);
                }
            }
        }
        // A table has no order, and a list of features is a set. So the request sorts each by its text, and a reorder
        // of entries keeps it.
        let names = cx.names().read();
        for requirement in request.requirements.iter_mut().chain(&mut request.removed) {
            if let Some(spec) = requirement.dep.spec.as_mut() {
                spec.features.sort_by(|a, b| names.text(*a).cmp(names.text(*b)));
            }
        }
        drop(names);
        for list in [&mut request.requirements, &mut request.removed] {
            order(list);
        }
        request.patches.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(request)
    }
}

/// Sorts `requirements` by the key that wrote each one, then by its member and its table.
pub(super) fn order(requirements: &mut [Requirement]) {
    requirements
        .sort_by(|a, b| (&a.id, a.member, a.dep.class, a.dep.krate).cmp(&(&b.id, b.member, b.dep.class, b.dep.krate)));
}

/// The key path of the entry of `dep` in the manifest of `package`, as `test-deps.tokio` or `crates.cli.deps.clap`.
pub(super) fn entry(package: &Package, dep: &Dep, names: &Interner) -> String {
    let table = match (dep.krate, dep.class) {
        (Some(krate), _) => format!("crates.{}.deps", names.text(package.crates[krate as usize].name)),
        (None, DepClass::Normal) => "deps".to_owned(),
        (None, DepClass::Test) => "test-deps".to_owned(),
        (None, DepClass::Build) => "build-deps".to_owned(),
    };
    format!("{table}.{}", names.text(dep.name))
}

/// Whether a build dependency or a proc macro of the domain reaches each member through member edges, in the order of
/// `packages`.
fn host_reachable(packages: &[Value<Package>]) -> Vec<bool> {
    let index: FastMap<_, usize> = (packages.iter().enumerate())
        .map(|(position, package)| (package.name, position))
        .collect();
    // The member edges of each member, each with whether it starts the host role.
    let edges: Vec<Vec<(usize, bool)>> = (packages.iter())
        .map(|package| {
            let proc_macro = (package.crates.iter()).any(|krate| krate.kind == CrateKind::ProcMacro);
            (package.deps.iter())
                .filter_map(|dep| match dep.target {
                    Target::Member(name) => Some((*index.get(&name)?, proc_macro || dep.class == DepClass::Build)),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let mut pending: Vec<usize> = (edges.iter().flatten())
        .filter(|(_, host)| *host)
        .map(|(to, _)| *to)
        .collect();
    let mut host = vec![false; packages.len()];
    while let Some(next) = pending.pop() {
        if !std::mem::replace(&mut host[next], true) {
            pending.extend(edges[next].iter().map(|(to, _)| *to));
        }
    }
    host
}
