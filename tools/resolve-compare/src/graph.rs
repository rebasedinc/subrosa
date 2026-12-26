//! Complete build graphs from the resolved bindings and feature entries. Each export has one canonical order.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use subrosa::{
    format::semver::Version,
    model::{
        Names, Sym,
        hash::{FastMap, FastSet},
    },
    project::{self, DepClass, Entry},
    resolve::{self, ResolveRequest},
};

use cargo::{
    resolver::Resolve,
    util::interning::InternedString,
    workspace::{Dependency, FeatureValue, PackageId, dependency::DepKind},
};

/// The name and the version of a package, which name its record.
pub(super) fn identity(package: PackageId) -> String {
    format!("{} {}", package.name(), package.version())
}

/// The table that declares `edge`.
fn class(edge: &Dependency) -> &'static str {
    match edge.kind() {
        DepKind::Normal => "normal",
        DepKind::Build => "build",
        DepKind::Development => "dev",
    }
}

/// Whether `binding` of a graph is that of `edge`.
pub(super) fn binds(binding: &Value, edge: &Dependency) -> bool {
    binding[0] == edge.name_in_toml().as_str()
        && binding[1] == class(edge)
        && binding[2].as_str() == edge.platform().map(ToString::to_string).as_deref()
}

/// A step of the Cargo feature walk.
enum Step {
    /// A package is in the build.
    Package(PackageId),
    /// A feature of a package is on.
    Feature(PackageId, InternedString),
    /// An optional dependency of a package, by its name in the manifest, is on.
    Optional(PackageId, InternedString),
}

/// The complete build graph of `resolve`. Features unify across applicable graph edges, as in Cargo. Non-optional
/// edges always apply. Optional edges require dependent features through `dep:x`, `x/f`, or implicit `x`. A weak
/// `x?/f` asks for `f` only where `x` is on. The resolver of Cargo turns `x` on for `x?/f` too (`dep_cache.rs`), so
/// its lock holds packages that no build compiles.
pub(super) fn cargo(resolve: &Resolve, root: PackageId) -> Value {
    let (mut reached, mut features, mut optional) = (FastSet::default(), FastSet::default(), FastSet::default());
    // The features that each optional dependency of a package gets once it is on.
    let mut waiting: FastMap<(PackageId, InternedString), Vec<InternedString>> = FastMap::default();
    let mut steps = vec![Step::Package(root)];
    steps.extend((resolve.summary(root).features().keys()).map(|&feature| Step::Feature(root, feature)));
    let edges = |package: PackageId, name: InternedString| {
        (resolve.deps(package)).flat_map(move |(dep, edges)| {
            (edges.iter())
                .filter(move |edge| edge.name_in_toml() == name)
                .map(move |edge| (dep, edge))
        })
    };
    // What an edge that applies asks for: its package, its features, and `default`.
    let apply = |dep: PackageId, edge: &Dependency, steps: &mut Vec<Step>| {
        steps.push(Step::Package(dep));
        steps.extend(edge.features().iter().map(|&feature| Step::Feature(dep, feature)));
        if edge.uses_default_features() {
            steps.push(Step::Feature(dep, "default".into()));
        }
    };
    while let Some(step) = steps.pop() {
        match step {
            Step::Package(package) if reached.insert(package) => {
                for (dep, edges) in resolve.deps(package) {
                    for edge in edges.iter().filter(|edge| !edge.is_optional()) {
                        apply(dep, edge, &mut steps);
                    }
                }
            }
            Step::Feature(package, feature) if features.insert((package, feature)) => {
                let map = resolve.summary(package).features();
                for value in map.get(&feature).into_iter().flatten() {
                    match *value {
                        FeatureValue::Feature(other) => steps.push(Step::Feature(package, other)),
                        FeatureValue::Dep { dep_name } => steps.push(Step::Optional(package, dep_name)),
                        FeatureValue::DepFeature {
                            dep_name,
                            dep_feature,
                            weak,
                        } => {
                            if !weak {
                                steps.push(Step::Optional(package, dep_name));
                                // As `require_dep_feature`: a strong `x/f` on optional `x` also turns on feature `x`.
                                if map.contains_key(&dep_name)
                                    && edges(package, dep_name).any(|(_, edge)| edge.is_optional())
                                {
                                    steps.push(Step::Feature(package, dep_name));
                                }
                            }
                            let on = optional.contains(&(package, dep_name));
                            for (dep, edge) in edges(package, dep_name) {
                                if !edge.is_optional() || on {
                                    steps.push(Step::Feature(dep, dep_feature));
                                }
                            }
                            if !on {
                                waiting.entry((package, dep_name)).or_default().push(dep_feature);
                            }
                        }
                    }
                }
            }
            Step::Optional(package, name) if optional.insert((package, name)) => {
                let asked = waiting.remove(&(package, name)).unwrap_or_default();
                for (dep, edge) in edges(package, name).filter(|(_, edge)| edge.is_optional()) {
                    apply(dep, edge, &mut steps);
                    steps.extend(asked.iter().map(|&feature| Step::Feature(dep, feature)));
                }
            }
            _ => {}
        }
    }
    let bindings = |package: PackageId| -> BTreeSet<_> {
        resolve
            .deps(package)
            .flat_map(|(target, edges)| {
                edges
                    .iter()
                    .filter(|edge| !edge.is_optional() || optional.contains(&(package, edge.name_in_toml())))
                    .map(move |edge| {
                        (
                            edge.name_in_toml().to_string(),
                            class(edge),
                            edge.platform().map(ToString::to_string),
                            identity(target),
                        )
                    })
            })
            .collect()
    };
    let records: std::collections::BTreeMap<_, _> = reached
        .into_iter()
        .filter(|&package| package != root)
        .map(|package| {
            let declared = resolve.summary(package).features();
            let active: BTreeSet<_> = features
                .iter()
                .filter(|&&(of, feature)| of == package && declared.contains_key(&feature))
                .map(|&(_, feature)| feature.to_string())
                .collect();
            (
                identity(package),
                json!({"features": active, "edges": bindings(package), "source": "crates-io"}),
            )
        })
        .collect();
    json!({"records": records, "roots": bindings(root)})
}

/// The least feature closure of the accepted bindings, from the input records alone.
pub(super) fn sr(solution: &resolve::Solution, request: &ResolveRequest, names: &Names) -> Value {
    let mut active: Vec<BTreeSet<Sym>> = vec![BTreeSet::new(); solution.records().len()];
    let mut work = Vec::new();
    let mut ask = |record: usize, dep: &project::Dep| {
        work.extend(dep.spec().features.iter().map(|&feature| (record, feature)));
        if dep.spec().default_features {
            let default = names.intern("default").expect("the names take each name");
            if solution.records()[record]
                .candidate()
                .features
                .iter()
                .any(|f| f.name == default)
            {
                work.push((record, default));
            }
        }
    };
    // A requirement that binds a member (no record) has no record to ask.
    for (requirement, &record) in request.requirements.iter().zip(solution.requirements()) {
        if let Some(record) = record {
            ask(record as usize, &requirement.dep);
        }
    }
    for record in solution.records() {
        for &(edge, target) in record.edges() {
            ask(target as usize, &record.candidate().deps[edge as usize]);
        }
    }
    while let Some((index, feature)) = work.pop() {
        if !active[index].insert(feature) {
            continue;
        }
        let record = &solution.records()[index];
        let candidate = record.candidate();
        let declared = candidate
            .features
            .iter()
            .find(|f| f.name == feature)
            .expect("a declared requested feature");
        for &entry in &declared.enables {
            match Entry::read(names, entry).expect("the names take each name") {
                Entry::Feature(other) => work.push((index, other)),
                Entry::Weak(dep, wanted) => {
                    work.extend(record.edges().iter().filter_map(|&(edge, target)| {
                        (candidate.deps[edge as usize].name == dep).then_some((target as usize, wanted))
                    }));
                }
                Entry::Implied(dep) => {
                    if record
                        .edges()
                        .iter()
                        .any(|&(edge, _)| candidate.deps[edge as usize].name == dep)
                    {
                        work.push((index, dep));
                    }
                }
                Entry::Dep(_) => {}
            }
        }
    }
    let names = names.read();
    let identity = |index: u32| {
        let candidate = solution.records()[index as usize].candidate();
        format!("{} {}", names.text(candidate.name), candidate.version)
    };
    let binding = |dep: &project::Dep, target: u32| {
        let class = match dep.class {
            DepClass::Normal => "normal",
            DepClass::Build => "build",
            DepClass::Test => "dev",
        };
        (
            names.text(dep.name).to_owned(),
            class,
            dep.spec().condition().map(ToString::to_string),
            identity(target),
        )
    };
    let records: std::collections::BTreeMap<_, _> = solution
        .records()
        .iter()
        .enumerate()
        .map(|(index, record)| {
            let features: BTreeSet<_> = active[index].iter().map(|&feature| names.text(feature)).collect();
            let edges: BTreeSet<_> = record
                .edges()
                .iter()
                .map(|&(edge, target)| binding(&record.candidate().deps[edge as usize], target))
                .collect();
            (
                identity(index as u32),
                json!({"features": features, "edges": edges, "source": "crates-io"}),
            )
        })
        .collect();
    let roots: BTreeSet<_> = request
        .requirements
        .iter()
        .zip(solution.requirements())
        .filter_map(|(requirement, &target)| Some(binding(&requirement.dep, target?)))
        .collect();
    json!({"records": records, "roots": roots})
}

/// The packages that only `side` holds. When both hold the same packages, each feature and binding that only `side` has.
pub(super) fn only(side: &Value, other: &Value) -> Vec<String> {
    let (mine, theirs) = (records(side), records(other));
    let mut found: Vec<_> = (mine.keys().filter(|&id| !theirs.contains_key(id)).cloned()).collect();
    if mine.keys().eq(theirs.keys()) {
        for (id, a, b) in pairs(side, other) {
            let extra = items(a).filter(|item| !items(b).any(|other| other == *item));
            found.extend(extra.map(|item| format!("{id}: {item}")));
        }
    }
    found
}

/// How many dependencies get an older version line in `side` than in `other`. Versions of two lines are not compatible.
/// Only the root and the packages of both graphs have dependencies to compare.
pub(super) fn older(side: &Value, other: &Value) -> usize {
    let version = |edge: &Value| {
        let text = edge[3].as_str().and_then(|target| target.split(' ').nth(1));
        Version::parse(text.expect("a target with a version")).expect("the version of a package")
    };
    pairs(side, other)
        .flat_map(|(_, a, b)| items(a).map(move |edge| (edge, b)))
        .filter(|(edge, b)| {
            // A binding is its name, its table, its platform and its target. A feature is a text.
            let same = |other: &&Value| edge.is_array() && (0..3).all(|at| other[at] == edge[at]);
            items(b).find(same).is_some_and(|other| {
                let (mine, theirs) = (version(edge), version(other));
                mine < theirs && mine.compat_bucket() != theirs.compat_bucket()
            })
        })
        .count()
}

pub(super) fn records(graph: &Value) -> &Map<String, Value> {
    graph["records"].as_object().expect("a graph has records")
}

pub(super) fn items(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array().into_iter().flatten()
}

/// The features and the bindings of each package of both graphs, and the bindings of the root, where they differ.
fn pairs<'v>(side: &'v Value, other: &'v Value) -> impl Iterator<Item = (&'v str, &'v Value, &'v Value)> {
    records(side)
        .iter()
        .filter_map(|(id, record)| Some((id, record, records(other).get(id)?)))
        .flat_map(|(id, a, b)| ["features", "edges"].map(|key| (id.as_str(), &a[key], &b[key])))
        .chain([("the root", &side["roots"], &other["roots"])])
        .filter(|(_, a, b)| a != b)
}
