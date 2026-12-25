//! The text of the root manifest: the workspace, its defaults, and the source and table of each dependency.

use super::FUZZ;
use super::{Line, Member, Revisions, Text, line, outside};
use crate::{
    format::{
        cfg::Condition,
        toml::{key, quote, string_array, tables},
    },
    project::{
        Edition,
        cargo::{self, CargoDep, CargoLint, CargoManifest, CargoWorkspace, Field, Publish},
        rooted,
    },
    vcs::Revision,
};
use std::{fmt::Write as _, path::Path};

/// The root is implicit. Write its position only if the explicit members would move it.
/// Cargo orders path dependencies by their original target spelling. A native condition can normalize that spelling.
pub(super) fn member_dirs<'a>(
    names: &crate::model::Interner,
    packages: &[Member<'_>],
    visits: &'a [String],
    fuzz: Option<&str>,
    report: &mut Vec<Line>,
) -> Vec<&'a str> {
    let mut dirs: Vec<_> = visits
        .iter()
        .map(String::as_str)
        .filter(|dir| !dir.is_empty())
        .collect();
    let root = visits.iter().position(String::is_empty);
    let conditional = packages.iter().any(|m| {
        m.package
            .deps
            .iter()
            .any(|dep| matches!(dep.target, crate::project::Target::Member(_)) && dep.spec().when.is_some())
    });
    if root.is_some_and(|at| at < dirs.len()) || conditional {
        let positions = |dirs: &[&str]| {
            let members = packages.iter().filter(|m| Some(m.dir) != fuzz).map(|m| m.package);
            crate::project::discover::visit_order(names, members, dirs.iter().copied())
        };
        let mut order = positions(&dirs);
        if let Some(at) = root
            && order.get(Path::new("")) != Some(&at)
        {
            dirs.insert(at, ".");
            order = positions(&dirs);
        }
        if let Some((_, changed)) = visits
            .iter()
            .enumerate()
            .find(|(i, m)| order.get(Path::new(m)) != Some(i))
        {
            report.push(line(
                "SR3002",
                "Cargo.toml",
                "the order of `workspace.members`".to_owned(),
                &format!("the order of path dependencies changes the position of `{changed}` in Cargo metadata"),
            ));
        }
    }
    dirs
}

pub(super) fn workspace_text(
    workspace: &CargoWorkspace,
    (members, revisions, dirs): (&[cargo::Member], &Revisions, Vec<&str>),
    (fuzz, defaults, shared_license): (Option<&str>, Option<&[String]>, bool),
    text: &mut Text,
    report: &mut Vec<Line>,
) {
    text.item(&["workspace"]);
    text.item(&["workspace", "package"]);
    text.push_str("[workspace]\n");
    let mut listed: Vec<_> = dirs.into_iter().chain(fuzz).map(quote).collect();
    // Each `exclude` entry is a `!` entry, which holds no member, so the export writes it back.
    for entry in &workspace.exclude {
        let dir = rooted(Path::new(""), entry);
        let held = (members.iter()).find(|member| !member.dir.is_empty() && Path::new(&member.dir).starts_with(&dir));
        let why = match held {
            // The domain of the member keeps it apart now.
            Some(member) if Some(member.dir.as_str()) == fuzz => continue,
            _ if outside(entry) => "an import writes nothing outside its root".to_owned(),
            _ if !crate::project::manifest::relative(&dir, false) => {
                "a `!` entry of `members` is a path of names".to_owned()
            }
            Some(member) => format!(
                "it holds the member `{}`, and a `!` entry of `members` holds none",
                member.dir
            ),
            None => {
                listed.push(quote(&format!("!{dir}")));
                continue;
            }
        };
        report.push(line(
            "SR3002",
            "Cargo.toml",
            format!("`{entry}` of `workspace.exclude`"),
            &why,
        ));
    }
    text.item(&["workspace", "members"]);
    text.item(&["workspace", "exclude"]);
    writeln!(text, "members = [{}]", listed.join(", ")).unwrap_or_default();
    default_text(defaults, text);
    for (field, value) in &workspace.fields {
        if *field == "license" && !shared_license {
            continue;
        }
        text.item(&["workspace", "package", field]);
        writeln!(text, "{field} = {}", quote(value)).unwrap_or_default();
    }
    for (list, items) in &workspace.lists {
        list_text((list, items), ("Cargo.toml", "workspace.package"), text, report);
    }
    if let Some(publish) = &workspace.publish {
        text.item(&["workspace", "package", "publish"]);
        publish_text(publish, text);
    }
    // A shared requirement is named as its package, and an entry that inherits a renamed one names the package.
    let mut shared = text.part();
    let (kept, repeated) = shared_kept(workspace, members);
    for dep in repeated {
        report.push(line(
            "SR3002",
            "Cargo.toml",
            format!("`package` of `workspace.dependencies.{}`", dep.name),
            "a shared requirement is named as its package, and another one has that name, so each use writes it",
        ));
    }
    for dep in kept {
        let package = dep.package.as_deref().unwrap_or(&dep.name);
        let dep = CargoDep {
            package: None,
            ..dep.clone()
        };
        // The features and `default-features` of the entry, which each use takes.
        let mut extra = Vec::new();
        if !dep.features.is_empty() {
            extra.push(format!("features = {}", string_array(&dep.features)));
        }
        if dep.default_features == Some(false) {
            extra.push("default-features = false".to_owned());
        }
        git_lines(
            &dep,
            revisions,
            ("Cargo.toml", &format!("git dependency `{}`", dep.name)),
            report,
        );
        shared.item(&["workspace", "dependencies", &dep.name]);
        writeln!(shared, "{} = {}", key(package), source_text(&dep, &extra, revisions)).unwrap_or_default();
    }
    if !shared.is_empty() {
        text.table("[workspace.deps]", &[&["workspace", "dependencies"]], &shared);
    }
    // subrosa reads none of `[workspace.metadata]`, so it goes as written.
    let metadata = workspace.metadata.as_deref();
    text.items(
        &metadata
            .and_then(|metadata| tables("workspace.metadata", metadata))
            .unwrap_or_default(),
    );
}

/// Writes the default packages once in the root manifest.
pub(super) fn default_text(defaults: Option<&[String]>, text: &mut Text) {
    if let Some(names) = defaults {
        text.item(&["workspace", "default-members"]);
        writeln!(text, "default-members = {}", string_array(names)).unwrap_or_default();
    }
}

/// `[domains.fuzz]`, which holds the package of `cargo fuzz init` at `fuzz` that is the root of its own workspace, so its
/// lock stays apart. It takes the channel of the toolchain file of that package.
pub(super) fn domain_text(fuzz: Option<(&str, Option<&str>)>, text: &mut Text) {
    if let Some((dir, channel)) = fuzz {
        write!(text, "\n[domains.{FUZZ}]\nroot = {0}\nmembers = [{0}]\n", quote(dir)).unwrap_or_default();
        if let Some(channel) = channel {
            writeln!(text, "toolchain = {}", quote(channel)).unwrap_or_default();
        }
    }
}

/// Shared requirements that `[workspace.deps]` can hold, named by package, and those it cannot hold. Later
/// requirements for the same package appear at each use (wasmtime: `anyhow-for-testing`). Requirements for members,
/// or packages with member names, appear in neither group. Each use names the member or writes its source.
pub(super) fn shared_kept<'w>(
    workspace: &'w CargoWorkspace,
    members: &[cargo::Member],
) -> (Vec<&'w CargoDep>, Vec<&'w CargoDep>) {
    let (mut kept, mut repeated): (Vec<&CargoDep>, Vec<&CargoDep>) = (Vec::new(), Vec::new());
    let package = |dep: &'w CargoDep| dep.package.as_deref().unwrap_or(&dep.name);
    let dirs: crate::model::hash::FastSet<_> = members.iter().map(|member| member.dir.as_str()).collect();
    let names: crate::model::hash::FastSet<_> = members.iter().map(|member| member.name.as_str()).collect();
    let mut packages = crate::model::hash::FastSet::default();
    for dep in &workspace.dependencies {
        let path = cargo::path_of(dep, None, (Path::new(""), Path::new("")));
        if names.contains(package(dep)) || path.as_deref().is_some_and(|path| dirs.contains(path)) {
            continue;
        }
        if packages.insert(package(dep)) {
            kept.push(dep);
        } else {
            repeated.push(dep);
        }
    }
    (kept, repeated)
}

/// Writes the list `name` of `items` of the table `table` of `file`: each pattern of `include` and `exclude` in its native
/// form, and a SR3002 line for each one that has none.
pub(super) fn list_text(
    (name, items): (&str, &[String]),
    (file, table): (&str, &str),
    text: &mut Text,
    report: &mut Vec<Line>,
) {
    let mut kept = Vec::with_capacity(items.len());
    for item in items {
        match matches!(name, "include" | "exclude") {
            false => kept.push(quote(item)),
            true => match pattern(item) {
                Some(native) => kept.push(quote(&native)),
                None => report.push(line(
                    "SR3002",
                    file,
                    format!("the pattern `{item}` of `{table}.{name}`"),
                    "a native pattern has no `**` inside, `!`, `?`, or `[`: list the paths that it takes",
                )),
            },
        }
    }
    let path: Vec<&str> = table.split('.').chain([name]).collect();
    text.item(&path);
    writeln!(text, "{name} = [{}]", kept.join(", ")).unwrap_or_default();
}

/// The native form of the pattern `cargo` of `include` or `exclude`, which Cargo reads as `.gitignore` does: a `/` at
/// its start or inside matches from the package directory, and one at its end matches only a directory, which a native
/// pattern takes with each file below it. `**/` at its start is a name at any depth, and `/**` or `/**/*` at its end is a
/// directory. `None` for a pattern with no native form.
fn pattern(cargo: &str) -> Option<String> {
    let text = cargo.strip_suffix('/').unwrap_or(cargo);
    let native = match text.strip_prefix("**/") {
        Some(name) if !name.contains('/') => name.to_owned(),
        Some(_) => return None,
        None => match text.strip_suffix("/**/*").or_else(|| text.strip_suffix("/**")) {
            Some(dir) if dir.contains('/') => dir.to_owned(),
            Some(dir) => format!("/{dir}"),
            None => text.to_owned(),
        },
    };
    crate::source::pattern(&native).then_some(native)
}

pub(super) fn publish_text(publish: &Publish, text: &mut Text) {
    match publish {
        Publish::On => text.push_str("publish = true\n"),
        Publish::To(registries) => {
            writeln!(text, "publish = {}", string_array(registries)).unwrap_or_default();
        }
    }
}

/// The requirement and source of a dependency as an inline table or string, with `extra` use keys. A short `rev` takes
/// its full revision from `revisions` ([`full`]).
pub(super) fn source_text(dep: &CargoDep, extra: &[String], revisions: &Revisions) -> String {
    let mut parts = Vec::new();
    // Each source keeps its version. Cargo checks it against the package of a path or a git source, and publishes it in
    // place of that source. Cargo builds a path dependency from its path.
    if let Some(version) = &dep.version {
        parts.push(format!("version = {}", quote(version)));
    }
    match (&dep.git, &dep.path) {
        (_, Some(path)) => parts.push(format!("path = {}", quote(path))),
        (Some((url, reference)), None) => {
            parts.push(format!("git = {}", quote(url)));
            parts.push(match reference {
                Some(crate::project::GitRef::Rev(rev)) => {
                    format!("rev = {}", quote(full(revisions, url, rev).unwrap_or(rev)))
                }
                Some(crate::project::GitRef::Tag(tag)) => format!("tag = {}", quote(tag)),
                Some(crate::project::GitRef::Branch(branch)) => format!("branch = {}", quote(branch)),
                None => "branch = \"HEAD\"".to_owned(),
            });
        }
        (None, None) => {
            if let Some(registry) = &dep.registry {
                parts.push(format!("registry = {}", quote(registry)));
            }
        }
    }
    if let Some(package) = &dep.package {
        parts.push(format!("package = {}", quote(package)));
    }
    parts.extend(extra.iter().cloned());
    match &parts[..] {
        [only]
            if dep.registry.is_none()
                && let Some(version) = only.strip_prefix("version = ") =>
        {
            version.to_owned()
        }
        _ => format!("{{ {} }}", parts.join(", ")),
    }
}

/// The full revision for git source `url`'s short `rev`. Selects the one revision of that URL in
/// `revisions` with that prefix. `None` for a full revision, a name under `refs/`, and a revision that `revisions`
/// does not give once.
pub(crate) fn full<'r>(revisions: &'r Revisions, url: &str, rev: &str) -> Option<&'r str> {
    let short = short(rev)?;
    let mut found = (revisions.iter()).filter(|(at, revision)| at == url && revision.starts_with(&short));
    match (found.next(), found.next()) {
        (Some((_, revision)), None) => Some(revision),
        _ => None,
    }
}

/// The short revision that `rev` writes, in lower case: hex digits, and no full revision. `None` for each other `rev`.
pub(super) fn short(rev: &str) -> Option<String> {
    let short = rev.to_ascii_lowercase();
    let hex = !short.is_empty() && short.bytes().all(|byte| byte.is_ascii_hexdigit());
    (hex && Revision::of_hex(&short).is_none()).then_some(short)
}

/// Each short `rev` of the git sources of `root` and `members` that `revisions` does not give, by its URL and as
/// written, each once. A resolve gives it.
pub(super) fn unresolved(
    (root, config): (&CargoManifest, &CargoManifest),
    members: &[Member<'_>],
    revisions: &Revisions,
    registry: &impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let deps = (root.workspace.iter().flat_map(|workspace| &workspace.dependencies))
        .chain(
            root.patches
                .iter()
                .chain(&config.patches)
                .chain(
                    members
                        .iter()
                        .filter(|member| super::apart(root, member.dir, member.manifest))
                        .flat_map(|member| &member.manifest.patches),
                )
                .filter(|patch| patch.replace.is_some() || patch.source == "crates-io" || registry(&patch.source))
                .map(|patch| &patch.dep),
        )
        .chain(members.iter().flat_map(|member| &member.manifest.deps));
    let mut found: Vec<(String, String)> = Vec::new();
    for dep in deps {
        if let Some((url, Some(crate::project::GitRef::Rev(rev)))) = &dep.git
            && short(rev).is_some()
            && full(revisions, url, rev).is_none()
            && !found.iter().any(|(at, held)| at == url && held == rev)
        {
            found.push((url.clone(), rev.clone()));
        }
    }
    found
}

/// Report lines for `dep`'s git source, `what` in `file`. Without a reference, import pins the default
/// branch. A short `rev` expands through `revisions`.
pub(super) fn git_lines(dep: &CargoDep, revisions: &Revisions, (file, what): (&str, &str), report: &mut Vec<Line>) {
    match &dep.git {
        Some((_, None)) => {
            let why = "native needs one reference, so the import pins `branch = \"HEAD\"`";
            report.push(line("SR3004", file, what.to_owned(), why));
        }
        Some((url, Some(crate::project::GitRef::Rev(rev)))) if let Some(revision) = full(revisions, url, rev) => {
            let why = format!("a native `rev` names a full revision, so the import writes `{revision}`");
            report.push(line("SR3004", file, format!("`rev = \"{rev}\"` of {what}"), &why));
        }
        _ => {}
    }
}

/// `dep` with an explicit source, including sources from its `shared` entry. Paths start at the member in `dir`.
/// Registries use their names. A path or git source writes no registry.
pub(super) fn sourced(dep: &CargoDep, shared: Option<&CargoDep>, (dir, edition): (&str, Edition)) -> CargoDep {
    let source = shared.unwrap_or(dep);
    let up = "../".repeat(Path::new(dir).components().count());
    CargoDep {
        version: source.version.clone(),
        registry: Some(source.registry.as_deref().unwrap_or("crates-io").to_owned()),
        git: source.git.clone(),
        path: (source.path.as_ref()).map(|path| match shared {
            Some(_) => Path::new(&up).join(path).to_string_lossy().into_owned(),
            None => path.clone(),
        }),
        package: source.package.clone(),
        features: dep.enabled_features(shared).into_iter().map(str::to_owned).collect(),
        default_features: Some(dep.keeps_defaults(shared, edition)),
        ..dep.clone()
    }
}

/// The native entry of one dependency.
pub(super) fn dep_text(
    (dep, edition): (&CargoDep, Edition),
    shared: Option<&CargoDep>,
    member: Option<(&str, bool, Option<&crate::format::semver::Version>)>,
    (file, revisions): (&str, &Revisions),
    report: &mut Vec<Line>,
) -> String {
    // A use of an entry of `[workspace.deps]` writes what it adds to the entry. A use of a member writes each of its
    // features, because no shared entry holds them.
    let base = shared.filter(|_| member.is_none());
    let features: Vec<&str> = match base {
        Some(base) => (dep.features.iter())
            .map(String::as_str)
            .filter(|feature| !base.features.iter().any(|shared| shared == feature))
            .collect(),
        None => dep.enabled_features(shared),
    };
    let mut extra = Vec::new();
    if let Some(kinds) = dep
        .artifact
        .as_ref()
        .or_else(|| shared.and_then(|dep| dep.artifact.as_ref()))
    {
        let value = match &kinds[..] {
            [kind] => quote(kind),
            _ => string_array(kinds),
        };
        extra.push(format!("artifact = {value}"));
        if let Some(target) = dep
            .artifact_target
            .as_ref()
            .or_else(|| shared.and_then(|dep| dep.artifact_target.as_ref()))
        {
            extra.push(format!("target = {}", quote(target)));
        }
        if let Some(lib) = dep.lib.or_else(|| shared.and_then(|dep| dep.lib)) {
            extra.push(format!("lib = {lib}"));
        }
    }
    if !features.is_empty() {
        extra.push(format!("features = {}", string_array(&features)));
    }
    // Native takes the `default-features` of a use, so a use writes the value that Cargo gives it.
    let keeps = dep.keeps_defaults(shared, edition);
    if dep.ignored_defaults(shared, edition) {
        let what = format!("`default-features = false` of `{}`", dep.name);
        let why = "Cargo ignores it before edition 2024, because the workspace entry enables the default features";
        report.push(line("SR3004", file, what, why));
    }
    match base {
        Some(base) if keeps != base.default_features.unwrap_or(true) => {
            extra.push(format!("default-features = {keeps}"));
        }
        None if !keeps => extra.push("default-features = false".to_owned()),
        _ => {}
    }
    if dep.optional {
        extra.push("optional = true".to_owned());
    }
    if dep.public {
        extra.push("public = true".to_owned());
    }
    // Report only the build names that the dependency takes from the defaults of rustc.
    if let Some((platform, condition)) = &dep.platform {
        let mut builds: Vec<String> = Vec::new();
        if let Ok(Condition::Cfg(written)) = Condition::parse(platform) {
            written.options(&mut |name, value| {
                if cargo::dependency_default(name, value).is_some() && !builds.iter().any(|known| known == name) {
                    builds.push(name.to_owned());
                }
            });
        }
        for name in &builds {
            let why = "native has no build name in a platform, so it takes the default of rustc";
            report.push(line(
                "SR3004",
                file,
                format!("`{name}` in the platform of `{}`", dep.name),
                why,
            ));
        }
        let when = if builds.is_empty() {
            platform.clone()
        } else {
            condition.to_string()
        };
        extra.push(format!("when = {}", quote(&when)));
    }
    // A member, or a shared requirement of the workspace, is named and has no requirement of its own. A shared
    // requirement has the name of its package.
    let named = member.is_some() || shared.is_some();
    match member {
        Some((name, explicit, version)) => {
            let requirement = version.and_then(|v| dep.member_version(shared, v));
            if let Some(req) = requirement {
                extra.insert(0, format!("version = {}", quote(req)));
            }
            if explicit || requirement.is_some() {
                extra.insert(0, format!("member = {}", quote(name)));
            } else if name != dep.name {
                extra.insert(0, format!("package = {}", quote(name)));
            }
        }
        None => {
            let package = shared.and_then(|shared| shared.package.as_deref());
            if let Some(name) = package
                && name != dep.name
            {
                extra.insert(0, format!("package = {}", quote(name)));
            }
        }
    }
    if named {
        return match (&extra[..], features.is_empty()) {
            ([], _) => "true".to_owned(),
            ([only], false) if let Some(list) = only.strip_prefix("features = ") => list.to_owned(),
            _ => format!("{{ {} }}", extra.join(", ")),
        };
    }
    git_lines(
        dep,
        revisions,
        (file, &format!("git dependency `{}`", dep.name)),
        report,
    );
    source_text(dep, &extra, revisions)
}

/// What a member takes beside its own manifest: the lints of the flags of rustc, the cfgs of `--check-cfg`, and the
/// lints of the root `[lints]` before those of the flags.
pub(super) type Given<'g> = (&'g [CargoLint], &'g [String], &'g [CargoLint]);

/// The lints that Cargo gives `member`: its own table, else those of `workspace` when it inherits them, else none.
pub(in crate::project) fn given_lints<'l>(
    manifest: &'l CargoManifest,
    workspace: Option<&'l CargoWorkspace>,
) -> &'l [CargoLint] {
    match &manifest.lints {
        Some(Field::Own(lints)) => lints,
        Some(Field::Inherited) => workspace.map_or(&[], |workspace| &workspace.lints),
        None => &[],
    }
}
