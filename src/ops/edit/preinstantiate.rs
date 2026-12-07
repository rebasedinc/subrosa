//! A project edit that moves the selected async method bodies into a private library.

use std::{collections::BTreeMap, fmt::Write as _, path::Path};

use super::{Document, KEYWORDS, keys_of, strings, unedited};
use crate::{
    diagnostic::Diagnostic,
    engine::inputs::{DirEntries, PathKind},
    format::toml,
    model::Interner,
    ops::query::{Answer, Request, Session},
    project::{self, CrateKind, Dep, DepClass, Project, Root, Source, Target},
    sys::{fs, rt},
};

/// A text file in the proposed edit. Its original text supplies the base of an edit set.
#[derive(Debug)]
pub struct Change {
    /// The path relative to the workspace root.
    pub path: String,
    /// The original text, or none for a new file.
    pub before: Option<String>,
    /// The proposed text.
    pub after: String,
}

/// The edit set that moves each async method of `methods` into a helper library for the crate rooted at `file`. It
/// writes nothing: a candidate checks and accepts the edit set.
pub async fn preinstantiate(
    runtime: &rt::Context,
    request: &Request<'_>,
    file: &Path,
    methods: &[String],
) -> Answer<Vec<Change>> {
    Session::found(runtime, request, async |session, root| {
        let file = session.start_dir().join(file);
        propose(runtime, session, root, &file, methods).await
    })
    .await
}

async fn propose(
    runtime: &rt::Context,
    session: &mut Session,
    root: &Root,
    file: &Path,
    methods: &[String],
) -> Result<Vec<Change>, Vec<Diagnostic>> {
    let file = fs::confined(
        &root.dir,
        &fs::real(&root.dir).unwrap_or_else(|_| root.dir.to_path_buf()),
        file,
    )
    .map_err(|error| vec![unedited(&file.display().to_string(), &error.to_string())])?;
    let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
    let missing = || {
        refusal(
            &fs::slashed(&file),
            "name the root source file of a binary or a library in this workspace",
        )
    };
    let index = project.member_of(&file)?.ok_or_else(missing)?;
    let package = project.packages[index].decode()?;
    let target = package
        .crates
        .iter()
        .position(|krate| {
            matches!(krate.kind, CrateKind::Bin | CrateKind::Lib)
                && package.dir.join(project.names.read().text(krate.path)) == file
        })
        .ok_or_else(missing)?;
    let name = project.names.read().text(package.name).to_owned();
    if package.publish.as_ref().is_none_or(|registries| !registries.is_empty()) {
        return Err(refusal(
            &name,
            "a published package cannot depend on a private helper. Choose a private consuming package",
        ));
    }
    let helper = format!("{name}-preinstantiate");
    if package
        .rust_version
        .as_deref()
        .and_then(crate::resolve::release)
        .is_some_and(|v| (v.major, v.minor) < (1, 88))
    {
        return Err(refusal(
            &name,
            "preinstantiate needs Rust 1.88. This package supports an older compiler",
        ));
    }
    if helper.len() > 64 {
        return Err(refusal(&helper, "the helper package name exceeds 64 bytes"));
    }
    let dir = Path::new(&helper);
    let linked = helper.replace('-', "_");
    for member in &project.packages {
        let member = member.decode()?;
        if project.names.read().text(member.name) == helper {
            return Err(refusal(
                &helper,
                "this package already exists. Review its helper source",
            ));
        }
    }
    if package
        .deps
        .iter()
        .any(|dep| project.names.read().text(dep.name).replace('-', "_") == linked)
    {
        return Err(refusal(
            &helper,
            "the consuming package already uses this dependency name",
        ));
    }
    let source_dir = dir.join("src");
    fs::confined(&root.dir, &root.dir, &source_dir).map_err(|error| refusal(&helper, &error.to_string()))?;
    if session
        .engine
        .get::<PathKind>(runtime, &root.dir.join(dir))
        .await?
        .is_some()
    {
        let entries = session.engine.get::<DirEntries>(runtime, &root.dir.join(dir)).await?;
        let contents = session
            .engine
            .get::<DirEntries>(runtime, &root.dir.join(&source_dir))
            .await?;
        let vacant = entries.as_ref().as_ref().is_some_and(|entries| {
            entries
                .into_iter()
                .all(|entry| entry.name == "src" && entry.kind == fs::EntryKind::Dir)
        }) && contents.iter().flatten().next().is_none();
        if !vacant {
            return Err(refusal(
                &helper,
                "the helper directory already exists. Review its files",
            ));
        }
    }
    let (lib, deps, scoped) = sources(&project, &package.deps, target, &helper, methods)?;
    let mut workspace = Document::read(runtime, session, (root, Path::new(""))).await?;
    let mut members = workspace.members()?;
    if project::bang_entry(&members, dir).is_some() {
        return Err(refusal(&helper, "the workspace excludes this directory"));
    }
    if !project::takes(&members, dir) {
        members.push(helper.clone());
        workspace.set(&["workspace"], "members", &toml::string_array(&members))?;
    }
    let domain = project.package_domains[index];
    if domain != 0 {
        let path = ["domains", &project.domains[domain].name];
        let doc = workspace.parsed()?;
        let domains = doc.table(doc.root(), path[0]).ok().flatten();
        let domain = domains.and_then(|t| doc.table(t, path[1]).ok().flatten());
        let mut members = strings(&doc, domain.and_then(|t| doc.array(t, "members").ok().flatten()));
        if !project::takes(&members, dir) {
            members.push(helper.clone());
            workspace.set(&path, "members", &toml::string_array(&members))?;
        }
    }
    let mut changes = Vec::new();
    let mut consumer = if package.dir.as_os_str().is_empty() {
        workspace
    } else {
        manifest(&mut changes, workspace);
        Document::read(runtime, session, (root, &package.dir)).await?
    };
    if scoped {
        let names = project.names.read();
        let krate = &package.crates[target];
        let key = Document::crate_key(&consumer.parsed()?, names.text(krate.name), krate.kind);
        consumer.set(&["crates", &key, "deps"], &helper, "true")?;
    } else {
        consumer.set(&["deps"], &helper, "true")?;
    }
    manifest(&mut changes, consumer);
    let file_name = fs::slashed(&file);
    let bytes = session.engine.read(runtime, &root.dir.join(&file)).await?;
    let before = bytes
        .as_deref()
        .and_then(|s| std::str::from_utf8(s).ok())
        .ok_or_else(|| refusal(&file_name, "the crate root must hold UTF-8 Rust source"))?
        .to_owned();
    let end = if before.contains("\r\n") { "\r\n" } else { "\n" };
    let separator = if before.is_empty() || before.ends_with('\n') {
        ""
    } else {
        end
    };
    let after = format!(
        "{before}{separator}{end}extern crate {} as _;{end}",
        helper.replace('-', "_")
    );
    changes.push(Change {
        path: file_name,
        before: Some(before),
        after,
    });
    let package = format!(
        "[package]\nname = {0}\nedition = \"2021\"\nrust-version = \"1.88\"\npublish = []\n\n\
         [deps]\npreinstantiate = \"=0.1.2\"\n{deps}\n[crates.{0}]\nkind = \"lib\"\ntest = false\ndoctest = false\n",
        toml::quote(&helper)
    );
    for (path, after) in [
        (crate::MANIFEST, package),
        ("build.rs", BUILD.to_owned()),
        ("src/lib.rs", lib),
    ] {
        changes.push(Change {
            path: project::display(dir, path),
            before: None,
            after,
        });
    }
    Ok(changes)
}

fn manifest(changes: &mut Vec<Change>, doc: Document) {
    if let Some(before) = doc.old.filter(|old| old != &doc.text) {
        changes.push(Change {
            path: doc.file,
            before: Some(before),
            after: doc.text,
        });
    }
}

/// The helper source, dependency entries, and whether an entry belongs only to the selected crate.
fn sources(
    project: &Project,
    deps: &[Dep],
    target: usize,
    helper: &str,
    methods: &[String],
) -> Result<(String, String, bool), Vec<Diagnostic>> {
    let mut selected = BTreeMap::new();
    let mut entries = BTreeMap::new();
    let mut scoped = false;
    let names = project.names.read();
    for word in methods {
        let (path, arity) = async_method(word).ok_or_else(|| {
            refusal(
                word,
                "use dependency::Type::method/N, with 0 to 12 arguments including self",
            )
        })?;
        if selected.insert(path, arity).is_some_and(|old| old != arity) {
            return Err(refusal(word, "give the method one argument count"));
        }
        let alias = path.split("::").next().unwrap_or_default();
        let dep_name = alias.strip_prefix("r#").unwrap_or(alias);
        if entries.contains_key(dep_name) {
            continue;
        }
        let mut matches = deps.iter().filter(|dep| {
            dep.class == DepClass::Normal
                && dep.krate.is_none_or(|k| usize::try_from(k) == Ok(target))
                && names.text(dep.name).replace('-', "_") == dep_name
        });
        let dep = matches
            .next()
            .ok_or_else(|| refusal(alias, "name a direct dependency of the consuming crate"))?;
        let spec = dep.spec();
        if matches.next().is_some()
            || spec.optional
            || spec.when.is_some()
            || !spec.cfg.is_empty()
            || spec.artifact.is_some()
        {
            return Err(refusal(
                alias,
                "the helper needs an unconditional Rust library dependency",
            ));
        }
        if dep_name == "preinstantiate" {
            return Err(refusal(alias, "the helper uses this name for preinstantiate"));
        }
        scoped |= dep.krate.is_some();
        entries.insert(dep_name, dependency(&names, dep, helper)?);
    }
    if selected.is_empty() {
        return Err(refusal("selection", "name at least one async method"));
    }
    let mut lib =
        String::from("//! Compile the selected async methods for the consuming crate.\n\nuse preinstantiate as _;\n");
    let mut manifest = String::new();
    for (alias, line) in entries {
        let raw = if KEYWORDS.contains(&alias) { "r#" } else { "" };
        writeln!(lib, "use {raw}{alias} as _;").unwrap_or_default();
        manifest.push_str(&line);
    }
    lib.push_str(
        "\n/// Compile each selected future without calling it.\n#[cfg(share_async)]\npub fn compile_selected() {\n",
    );
    for (path, arity) in selected {
        writeln!(lib, "    preinstantiate::preinstantiate_async_fn_{arity}({path});").unwrap_or_default();
    }
    lib.push_str("}\n");
    Ok((lib, manifest, scoped))
}

/// The Rust path and argument count of a selected async method. The count includes the receiver.
/// A selection has a dependency, a type, a method, and a decimal argument count from zero to twelve.
#[must_use]
pub fn async_method(word: &str) -> Option<(&str, u8)> {
    let (path, count) = word.rsplit_once('/')?;
    let arity = count
        .parse::<u8>()
        .ok()
        .filter(|&n| n <= 12 && n.to_string() == count)?;
    let mut segments = path.split("::");
    if segments.clone().count() < 3
        || !segments.all(|s| {
            let name = s.strip_prefix("r#").unwrap_or(s);
            !name.is_empty()
                && name != "_"
                && name.starts_with(|c: char| c == '_' || c.is_alphabetic())
                && name.chars().all(|c| c == '_' || c.is_alphanumeric())
                && if s == name {
                    !KEYWORDS.contains(&name)
                } else {
                    !["crate", "self", "Self", "super"].contains(&name)
                }
        })
    {
        return None;
    }
    Some((path, arity))
}

/// The entry of `dep` in the manifest of the helper: its package, source, default features, and named features.
fn dependency(names: &Interner, dep: &Dep, helper: &str) -> Result<String, Vec<Diagnostic>> {
    let alias = names.text(dep.name);
    let mut keys = Vec::new();
    let named = match &dep.target {
        Target::Crate(_) => {
            return Err(refusal(
                alias,
                "a helper for a crate in the consuming package would introduce a cycle",
            ));
        }
        Target::Member(name) => names.text(*name),
        Target::External(req) => {
            if let Some(version) = &req.version {
                keys.push(("version", toml::quote(&version.to_string())));
            }
            let source = match &req.source {
                Source::Path(path) if !Path::new(path).is_absolute() => {
                    Source::Path(project::between(helper, Path::new(path)))
                }
                other => other.clone(),
            };
            keys.extend(keys_of(&source));
            names.text(req.name)
        }
    };
    if named != alias {
        keys.push(("package", toml::quote(named)));
    }
    let spec = dep.spec();
    if !spec.default_features {
        keys.push(("default-features", "false".to_owned()));
    }
    if !spec.features.is_empty() {
        let features: Vec<_> = spec.features.iter().map(|&f| names.text(f)).collect();
        keys.push(("features", toml::string_array(&features)));
    }
    let value = if keys.is_empty() {
        "true".to_owned()
    } else {
        let values: Vec<_> = keys
            .into_iter()
            .map(|(key, value)| format!("{key} = {value}"))
            .collect();
        format!("{{ {} }}", values.join(", "))
    };
    Ok(format!("{} = {value}\n", toml::quote(alias)))
}

/// The same optimization levels at which stock rustc shares compiled generic code.
const BUILD: &str = r#"//! Select the profiles in which rustc shares compiled method bodies.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(share_async)");
    if matches!(std::env::var("OPT_LEVEL").as_deref(), Ok("0" | "1" | "s" | "z")) {
        println!("cargo:rustc-cfg=share_async");
    }
}
"#;

/// SR1022 explains why this project edit cannot be formed.
fn refusal(place: &str, cause: &str) -> Vec<Diagnostic> {
    vec![unedited(place, cause)]
}
