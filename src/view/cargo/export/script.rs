//! The build script that gives stable Cargo a workspace program. Only the exported manifest selects it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::Path,
};

use super::{CrateKind, Dep, Diagnostic, Inputs, Lookup, Package, Target, View, between, bound, no_cargo_form};
use crate::{
    format::cfg::{Class, Condition, Predicate, class},
    project::Generator,
    toolchain::lower::{artifact_variable, short_variable},
};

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
    for package in view.packages.iter().filter(|p| p.member && !p.separate) {
        let tasks = inputs.generators.get(&package.dir).map_or(&[][..], Vec::as_slice);
        if tasks.iter().any(Generator::private)
            || !inputs.nightly() && package.deps.iter().any(|dep| dep.artifact.is_some())
        {
            let lookup = lookup.get_or_insert_with(|| Lookup::of(view));
            scripts.insert(package.dir.as_str(), script(view, lookup, inputs, package, tasks));
        }
    }
    scripts
}

/// The unique workspace binary selected by a task.
pub(super) fn program<'v>(view: &'v View, task: &Generator) -> Result<&'v Package, Diagnostic> {
    let name = &task.run[0];
    let mut tools = view
        .packages
        .iter()
        .filter(|p| p.member && !p.separate && p.crates.iter().any(|krate| krate.kind == "bin" && krate.name == *name));
    match (tools.next(), tools.next()) {
        (Some(package), None) => Ok(package),
        _ => Err(no_cargo_form(format!(
            "task `{}` needs one workspace binary named `{name}`",
            task.name
        ))),
    }
}

/// Cargo tracks a build script's declared paths. Include the sources of local libraries of the program.
/// An edit to one of them must start Cargo even when no file of the program changed.
fn sources<'v>(
    view: &'v View,
    lookup: &Lookup<'v>,
    start: &'v Package,
    consumer: &str,
    dirs: &mut BTreeSet<&'v str>,
) -> bool {
    let mut work = vec![start];
    while let Some(package) = work.pop() {
        if start.dir != consumer && package.dir == consumer {
            return false;
        }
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
    true
}

/// A library can build itself for a different platform. The nested build must exclude its own artifact.
fn exclusion(dep: &Dep) -> Option<String> {
    let Condition::Cfg(Predicate::Not(inner)) = Condition::parse(&dep.when.as_ref()?.0).ok()? else {
        return None;
    };
    let Predicate::Option(key, Some(value)) = *inner else {
        return None;
    };
    let name = format!("CARGO_CFG_{}", key.to_ascii_uppercase());
    (class(&key) == Class::Platform).then(|| format!("!env::var({name:?})?.split(',').any(|part| part == {value:?})"))
}

fn script<'v>(
    view: &'v View,
    lookup: &Lookup<'v>,
    inputs: &Inputs<'_>,
    owner: &'v Package,
    tasks: &[Generator],
) -> Result<String, Diagnostic> {
    let mut text = format!("{HEADER}\n{BUILD}\nfn main() -> Result<(), Box<dyn std::error::Error>> {{\n");
    let mut dirs = BTreeSet::new();
    let mut private = tasks.iter().filter(|task| task.private());
    if let Some(task) = private.next() {
        let tool = program(view, task)?;
        let refuse = |why: &str| no_cargo_form(format!("Cargo cannot run task `{}` because {why}", task.name));
        if super::super::build_script(owner).is_some() || private.next().is_some() {
            return Err(refuse("the package needs two build scripts"));
        }
        if task.outputs.iter().any(|file| file.starts_with("target/")) {
            return Err(refuse("it mixes private and public files"));
        }
        if tool.dir == owner.dir || !sources(view, lookup, tool, &owner.dir, &mut dirs) {
            return Err(refuse("its program depends on the consumer"));
        }
        dirs.insert(&owner.dir);
        let name = &task.run[0];
        let args = ["build", "--locked", "--package", &tool.name, "--bin", name];
        writeln!(
            text,
            r#"    let tool = build(&{args:?}, &env::var("HOST")?, &env::var("PROFILE")?, "bin", {name:?})?;
    let args: &[&str] = &{:?};
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?).canonicalize()?;
    let files = {:?};
    for name in files {{
        let mut path = out.clone();
        for part in name.split('/') {{
            path.push(part);
            if path.is_symlink() {{
                return Err(format!("{{name}} uses a symbolic link in OUT_DIR").into());
            }}
        }}
        if path.try_exists()? {{
            std::fs::remove_file(path)?;
        }}
    }}
    if !Command::new(tool).args(args).status()?.success() {{
        return Err("the generator failed".into());
    }}
    for name in files {{
        let path = out.join(name);
        if !path.try_exists()? || !path.symlink_metadata()?.is_file() || !path.canonicalize()?.starts_with(&out) {{
            return Err(format!("the generator did not write {{name}}").into());
        }}
    }}"#,
            &task.run[1..],
            task.outputs
        )
        .unwrap_or_default();
    }
    for dep in owner.deps.iter().filter(|_| !inputs.nightly()) {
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
        if dep.class != "normal" || dep.optional || dep.scope.is_some() || !dep.cfg.is_empty() {
            return Err(refused(
                "the program must be a required package dependency without extra cfgs",
            ));
        }
        let package = match &dep.target {
            Target::Crate => owner,
            Target::Member(name) => view
                .member(name)
                .filter(|p| !p.separate)
                .ok_or_else(|| refused("the program belongs to a separate workspace"))?,
            Target::External(..) => return Err(refused("the program must be another member of the workspace")),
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
                .find(|entry| matches!(&entry.condition, Condition::Target(name) if name == triple))
        });
        if domain.is_some_and(|d| d.toolchain.is_some()) || settings.is_some_and(|t| t.toolchain.is_some()) {
            return Err(refused("the program requires another compiler"));
        }
        let profile = settings
            .and_then(|entry| entry.profile.as_deref())
            .or_else(|| domain.and_then(|domain| domain.profile.as_deref()));
        let mut args = vec!["--locked", "--package", package.name.as_str()];
        if !dep.default_features {
            args.push("--no-default-features");
        }
        let features = dep.features.join(",");
        if !features.is_empty() {
            args.extend(["--features", features.as_str()]);
        }
        if !sources(view, lookup, package, &owner.dir, &mut dirs) {
            return Err(refused("the program depends on its consumer"));
        }
        if dep.target == Target::Crate {
            let Some(triple) = target.filter(|t| !matches!(*t, "host" | "target")) else {
                return Err(refused("a package that builds itself must name a second target"));
            };
            let guard = exclusion(dep)
                .filter(|_| !dep.default_features)
                .ok_or_else(|| refused("the second build must exclude its target and disable default features"))?;
            writeln!(text, "    if {guard} {{").unwrap_or_default();
            writeln!(
                text,
                "        if env::var(\"TARGET\")? == {triple:?} {{ return Err(\"the program depends on itself\".into()); }}"
            )
            .unwrap_or_default();
        } else if dep.when.is_some() {
            return Err(refused("the program is conditional"));
        }
        let target = match target {
            Some("host") => "&env::var(\"HOST\")?".to_owned(),
            Some(triple) if triple != "target" => format!("{triple:?}"),
            _ => "&env::var(\"TARGET\")?".to_owned(),
        };
        let profile = profile.map_or_else(|| "&env::var(\"PROFILE\")?".to_owned(), |p| format!("{p:?}"));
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
                write_build(&mut text, dep, (kind, &krate.name), &args, (&target, &profile));
            }
            if !found {
                return Err(refused("the declared artifact has no matching crate"));
            }
        }
        if dep.target == Target::Crate {
            text.push_str("    }\n");
        }
    }
    for dir in dirs.into_iter().chain(["Cargo.toml", "Cargo.lock"]) {
        let path = between(&owner.dir, Path::new(dir));
        writeln!(text, "    println!(\"cargo:rerun-if-changed={{}}\", {path:?});").unwrap_or_default();
    }
    let config = between(&owner.dir, Path::new(".cargo"));
    writeln!(text, "    if PathBuf::from({config:?}).is_dir() {{").unwrap_or_default();
    writeln!(
        text,
        "        println!(\"cargo:rerun-if-changed={{}}\", {config:?});\n    }}"
    )
    .unwrap_or_default();
    text.push_str("    Ok(())\n}\n");
    Ok(text)
}

/// One command selects one artifact and supplies the variables that the native compile receives.
fn write_build(
    text: &mut String,
    dep: &Dep,
    (kind, krate): (CrateKind, &str),
    args: &[&str],
    (target, profile): (&str, &str),
) {
    let file = super::super::target_name(kind, krate);
    let mut command = if kind == CrateKind::Bin {
        vec!["build", "--bin", krate]
    } else {
        // Building a Rust library beside the artifact can disable link-time optimization.
        vec!["rustc", "--lib", "--crate-type", kind.as_str()]
    };
    command.extend_from_slice(args);
    writeln!(
        text,
        "    let path = build(&{command:?}, {target}, {profile}, {:?}, {file:?})?;",
        kind.as_str()
    )
    .unwrap_or_default();
    let long = artifact_variable(kind, &dep.name, krate);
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

/// Cargo owns the target layout. Ask the selected compiler for the file name of a cross build or library.
const BUILD: &str = r#"
use std::{env, path::PathBuf, process::Command};

fn build(args: &[&str], target: &str, profile: &str, kind: &str, name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?).join("artifacts");
    let profile = if profile == "debug" { "dev" } else { profile };
    let mut cargo = Command::new(env::var_os("CARGO").ok_or("missing CARGO")?);
    // Even an empty value hides the flags of the other target in the Cargo configuration.
    if target != env::var("TARGET")? {
        cargo.env_remove("CARGO_ENCODED_RUSTFLAGS");
    }
    let status = cargo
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
