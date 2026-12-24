//! The comparison of the translated members with the members of Cargo.

use super::{Line, Revisions, full, line};
use crate::{
    diagnostic::Diagnostic,
    model::Interner,
    project::{Package, discover::display},
};
use std::path::Path;

/// Verification lines for the member in `dir`. SR3004 names crate roots that native discovery builds
/// and Cargo does not. SR3005 names other differences. Each package comes with the names of its engine. `repeated`
/// names dependencies explained by translation. A short `rev` of Cargo compares as the full
/// revision that `revisions` gives, which the translation writes. A cfg of `checked` comes from the flags of rustc of
/// the configuration, so neither side compares it.
pub(crate) fn compare(
    dir: &str,
    native: (&Package, &Interner),
    cargo: (&Package, &Interner),
    (repeated, revisions): (&[String], &Revisions),
    checked: &[String],
) -> Vec<Line> {
    let file = display(Path::new(dir), "Cargo.toml");
    let built = |path: &str| (cargo.0.crates.iter()).any(|krate| cargo.1.text(krate.path) == path);
    let mut report = Vec::new();
    for krate in &native.0.crates {
        let path = native.1.text(krate.path);
        // A case of a `ui` crate is no crate of Cargo.
        if !built(path) && krate.set.is_none() {
            let why = "native discovery builds it, and Cargo does not";
            report.push(line("SR3004", &file, format!("`{path}`"), why));
        }
    }
    let explained = |dep: &String| repeated.iter().any(|name| dep.split(' ').next() == Some(name));
    let parts = |(package, names): (&Package, &Interner), revisions: &Revisions, imported: bool| {
        let mut deps = deps_of(package, names, revisions);
        deps.retain(|dep| !explained(dep));
        [
            ("package", vec![identity(package, names)]),
            (
                "publish",
                package.publish.as_ref().map_or_else(
                    || vec!["true".to_owned()],
                    |names| vec![crate::format::toml::string_array(names)],
                ),
            ),
            ("crates", crates_of(package, names, built, imported)),
            ("dependencies", deps),
            ("features", features_of(package, names)),
            ("cfgs", cfgs_of(package, names, checked)),
        ]
    };
    for ((part, native), (_, cargo)) in parts(native, &[], false).into_iter().zip(parts(cargo, revisions, true)) {
        if native != cargo {
            let message = format!(
                "{} lowers differently from its Cargo manifest",
                display(Path::new(dir), crate::MANIFEST)
            );
            let difference = format!("{part}: native {}, Cargo {}", native.join("; "), cargo.join("; "));
            report.push(Line {
                file: display(Path::new(dir), crate::MANIFEST),
                key: part.to_owned(),
                diagnostic: Diagnostic::error("SR3005", message).note(difference),
            });
        }
    }
    report
}

fn identity(package: &Package, names: &Interner) -> String {
    let links = package.links.map(|links| names.text(links));
    format!(
        "{} {:?} {:?} links={links:?}",
        names.text(package.name),
        package.version,
        package.edition
    )
}

/// The names, roots and settings of the package targets that Cargo builds.
fn crates_of(package: &Package, names: &Interner, built: impl Fn(&str) -> bool, imported: bool) -> Vec<String> {
    // A case of a `ui` crate is no crate of Cargo, also where Cargo builds a test of its file.
    let mut crates: Vec<String> = (package.crates.iter())
        .filter(|krate| krate.set.is_none() && built(names.text(krate.path)))
        .filter(|krate| !imported || super::missing_requirement(krate, package, names).is_none())
        .map(|krate| {
            // The import reports and drops each feature of a dependency (wasmtime).
            let requires: Vec<&str> = (krate.requires.iter())
                .map(|&feature| names.text(feature))
                .filter(|feature| !feature.contains('/'))
                .collect();
            let path = names.text(krate.path);
            let name = names.text(krate.name);
            format!(
                "{name} {:?} {path} {:?} harness={} test={} doctest={} doc={} types={:?} requires={requires:?}",
                krate.kind, krate.edition, krate.harness, krate.test, krate.doctest, krate.doc, krate.crate_types.0
            )
        })
        .collect();
    crates.sort();
    crates
}

/// The dependencies of `package` as text, each short `rev` with the full revision that `revisions` gives.
fn deps_of(package: &Package, names: &Interner, revisions: &Revisions) -> Vec<String> {
    let mut deps = Vec::with_capacity(package.deps.len());
    for dep in &package.deps {
        let spec = dep.spec();
        let target = match &dep.target {
            crate::project::Target::Member(name) => format!("member {}", names.text(*name)),
            // Cargo and native discovery list the crates of a package in other orders, so the crate goes by its
            // name and kind.
            crate::project::Target::Crate(index) => match package.crates.get(*index) {
                Some(krate) => format!("crate {} {:?}", names.text(krate.name), krate.kind),
                None => format!("crate {index}"),
            },
            crate::project::Target::External(requirement) => {
                let expanded;
                let source = match &requirement.source {
                    crate::project::Source::Git {
                        url,
                        reference: crate::project::GitRef::Rev(rev),
                    } if let Some(revision) = full(revisions, url, rev) => {
                        expanded = crate::project::Source::Git {
                            url: url.clone(),
                            reference: crate::project::GitRef::Rev(revision.to_owned()),
                        };
                        &expanded
                    }
                    source => source,
                };
                format!(
                    "{} {:?} {source:?}",
                    names.text(requirement.name),
                    requirement.version.as_ref().map(ToString::to_string),
                )
            }
        };
        let features: Vec<&str> = spec.features.iter().map(|&feature| names.text(feature)).collect();
        let artifact = spec.artifact.as_deref().map_or_else(String::new, |artifact| {
            let kinds: Vec<String> = artifact
                .kinds
                .iter()
                .map(|(kind, name)| match name {
                    Some(name) => format!("{}:{}", kind.as_str(), names.text(*name)),
                    None => kind.as_str().to_owned(),
                })
                .collect();
            let target = artifact.target.map(|target| names.text(target));
            format!(" artifact={kinds:?} target={target:?} lib={}", artifact.lib)
        });
        deps.push(format!(
            "{} {:?} {target} features={features:?} default={} optional={} public={} when={:?}{artifact}",
            names.text(dep.name),
            dep.class,
            spec.default_features,
            spec.optional,
            spec.public,
            spec.condition().map(ToString::to_string)
        ));
    }
    deps.sort();
    deps
}

fn features_of(package: &Package, names: &Interner) -> Vec<String> {
    let mut features: Vec<String> = (package.features.iter())
        .map(|feature| {
            format!(
                "{} = {:?}",
                names.text(feature.name),
                feature.enables.iter().map(|&item| names.text(item)).collect::<Vec<_>>()
            )
        })
        .collect();
    features.sort();
    features
}

fn cfgs_of(package: &Package, names: &Interner, checked: &[String]) -> Vec<String> {
    let mut cfgs: Vec<String> = (package.cfgs.iter())
        .filter(|cfg| !checked.iter().any(|name| name == names.text(cfg.name)))
        .map(|cfg| {
            let values: Vec<&str> = cfg.values.iter().map(|&value| names.text(value)).collect();
            format!("{} = {values:?}", names.text(cfg.name))
        })
        .collect();
    cfgs.sort();
    cfgs
}
