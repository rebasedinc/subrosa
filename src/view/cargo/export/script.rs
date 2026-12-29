//! The build script that gives stable Cargo a workspace program. Only the exported manifest selects it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::Path,
};

use super::{CrateKind, Diagnostic, Inputs, Lookup, Package, Target, View, between, bound, no_cargo_form};
use crate::toolchain::lower::{artifact_variable, short_variable};

pub(crate) const NAME: &str = "subrosa-build.rs";
const HEADER: &str = "// sr export writes this file from subrosa.toml. Edit subrosa.toml, then run sr export.";

/// An export must leave a user file at the same path intact. Git can change the line endings.
pub(crate) fn generated(bytes: &[u8]) -> bool {
    super::lines_of(bytes).next() == Some(HEADER.as_bytes())
}

/// Iterate in path order so two runs report the same first error.
pub(super) type Scripts<'v> = BTreeMap<&'v str, Result<String, Diagnostic>>;

/// Render only entries that the native graph binds to a program. Keep each error until the whole export is ready.
pub(super) fn render<'v>(view: &'v View, inputs: &Inputs<'_>) -> Scripts<'v> {
    let mut scripts = Scripts::new();
    let mut lookup = None;
    if !inputs.nightly() {
        for package in view.packages.iter().filter(|p| p.member && !p.separate) {
            if package.deps.iter().any(|dep| dep.artifact.is_some()) {
                let lookup = lookup.get_or_insert_with(|| Lookup::of(view));
                scripts.insert(package.dir.as_str(), script(view, lookup, inputs, package));
            }
        }
    }
    scripts
}

/// Cargo tracks a build script's declared paths. Include the sources of local libraries of the program.
/// An edit to one of them must start Cargo even when no file of the program changed.
fn sources<'v>(view: &'v View, lookup: &Lookup<'v>, start: &'v Package, dirs: &mut BTreeSet<&'v str>) {
    let mut work = vec![start];
    while let Some(package) = work.pop() {
        if !package.tree && dirs.insert(&package.dir) {
            work.extend(
                package
                    .deps
                    .iter()
                    .filter(|dep| dep.class != "test")
                    .filter_map(|dep| bound(view, lookup, package, dep)),
            );
        }
    }
}

fn script<'v>(
    view: &'v View,
    lookup: &Lookup<'v>,
    inputs: &Inputs<'_>,
    owner: &'v Package,
) -> Result<String, Diagnostic> {
    let mut text = format!("{HEADER}\n{BUILD}\nfn main() -> Result<(), Box<dyn std::error::Error>> {{\n");
    let mut dirs = BTreeSet::new();
    for dep in &owner.deps {
        let Some(files) = &dep.artifact else { continue };
        let refused = |reason: &str| {
            no_cargo_form(format!(
                "stable Cargo cannot supply `{}` to `{}`: {reason}",
                dep.name, owner.name
            ))
        };
        if super::super::build_script(owner).is_some() {
            return Err(refused("the package already has a build script"));
        }
        if dep.class != "normal" || dep.optional || dep.scope.is_some() || dep.when.is_some() || !dep.cfg.is_empty() {
            return Err(refused("the program must be an unconditional package dependency"));
        }
        let Target::Member(name) = &dep.target else {
            return Err(refused("the program must be another member of the workspace"));
        };
        let Some(package) = view.member(name).filter(|p| !p.separate) else {
            return Err(refused("the program belongs to a separate workspace"));
        };
        let domain = inputs.domain(view, &dep.target);
        let target = files
            .target
            .as_deref()
            .or_else(|| domain.and_then(|d| d.target.as_deref()));
        let settings = target.and_then(|triple| {
            inputs
                .settings
                .targets
                .iter()
                .find(|t| t.condition.to_string() == triple)
        });
        if domain.is_some_and(|d| d.toolchain.is_some()) || settings.is_some_and(|t| t.toolchain.is_some()) {
            return Err(refused("the program requires another compiler"));
        }
        let profile = domain
            .and_then(|d| d.profile.as_deref())
            .or_else(|| settings.and_then(|t| t.profile.as_deref()));
        let mut args = vec!["build", "--locked", "--package", name.as_str()];
        if !dep.default_features {
            args.push("--no-default-features");
        }
        let features = dep.features.join(",");
        if !features.is_empty() {
            args.extend(["--features", features.as_str()]);
        }
        sources(view, lookup, package, &mut dirs);
        if dirs.contains(owner.dir.as_str()) {
            return Err(refused("the program depends on its consumer"));
        }
        let mut selected = BTreeSet::new();
        for selector in &files.kinds {
            let (kind, named) = selector
                .split_once(':')
                .map_or((selector.as_str(), None), |(k, n)| (k, Some(n)));
            let Some(kind @ (CrateKind::Bin | CrateKind::Cdylib | CrateKind::Staticlib)) = CrateKind::parse(kind)
            else {
                return Err(refused("the artifact must be a binary, a cdylib or a staticlib"));
            };
            let matches = package
                .crates
                .iter()
                .filter(|krate| krate.kind == kind.as_str() && named.is_none_or(|name| name == krate.name));
            let mut found = false;
            for krate in matches {
                found = true;
                if !selected.insert((&krate.kind, &krate.name)) {
                    continue;
                }
                let file = super::super::target_name(kind, &krate.name);
                let mut command = args.clone();
                if kind == CrateKind::Bin {
                    command.extend(["--bin", krate.name.as_str()]);
                } else {
                    command.push("--lib");
                }
                let target = match target {
                    Some("host") => "&env::var(\"HOST\")?".to_owned(),
                    Some(triple) if triple != "target" => format!("{triple:?}"),
                    _ => "&env::var(\"TARGET\")?".to_owned(),
                };
                let profile = profile.map_or_else(|| "&env::var(\"PROFILE\")?".to_owned(), |p| format!("{p:?}"));
                writeln!(
                    text,
                    "    let path = build(&{command:?}, {target}, {profile}, {:?}, {file:?})?;",
                    kind.as_str()
                )
                .unwrap_or_default();
                let long = artifact_variable(kind, &dep.name, &krate.name);
                let short = (file == dep.name).then(|| short_variable(kind, "FILE", &dep.name));
                for variable in std::iter::once(long).chain(short) {
                    writeln!(
                        text,
                        "    println!(\"cargo:rustc-env={variable}={{}}\", path.display());"
                    )
                    .unwrap_or_default();
                }
                let dir = short_variable(kind, "DIR", &dep.name);
                writeln!(
                    text,
                    "    println!(\"cargo:rustc-env={dir}={{}}\", path.parent().ok_or(\"missing artifact directory\")?.display());"
                )
                .unwrap_or_default();
            }
            if !found {
                return Err(refused("the declared artifact has no matching crate"));
            }
        }
    }
    for dir in dirs.into_iter().chain(["Cargo.toml", "Cargo.lock"]) {
        let path = between(&owner.dir, Path::new(dir));
        writeln!(text, "    println!(\"cargo:rerun-if-changed={{}}\", {path:?});").unwrap_or_default();
    }
    text.push_str("    Ok(())\n}\n");
    Ok(text)
}

/// Cargo owns the target layout. Ask the selected compiler for the file name of a cross build or library.
const BUILD: &str = r#"
use std::{env, path::PathBuf, process::Command};

fn build(args: &[&str], target: &str, profile: &str, kind: &str, name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?).join("artifacts");
    let profile = if profile == "debug" { "dev" } else { profile };
    let status = Command::new(env::var_os("CARGO").ok_or("missing CARGO")?)
        .args(args)
        .args(["--target", target, "--profile", profile, "--target-dir"])
        .arg(&out)
        .status()?;
    if !status.success() {
        return Err(format!("Cargo failed to build {name} for {target}").into());
    }
    let file = if kind == "bin" && target == env::var("HOST")? {
        format!("{name}{}", env::consts::EXE_SUFFIX)
    } else {
        let krate = name.replace('-', "_");
        let query = Command::new(env::var_os("RUSTC").ok_or("missing RUSTC")?)
            .args(["--target", target, "--print", "file-names", "--crate-name", &krate, "--crate-type", kind, "-"])
            .output()?;
        if !query.status.success() {
            return Err(String::from_utf8_lossy(&query.stderr).into_owned().into());
        }
        String::from_utf8(query.stdout)?.trim().replacen(&krate, name, 1)
    };
    let dir = match profile {
        "dev" | "test" => "debug",
        "bench" => "release",
        other => other,
    };
    let path = out.join(target).join(dir).join(file);
    if !path.is_file() {
        return Err(format!("Cargo did not build {}", path.display()).into());
    }
    Ok(path)
}
"#;
