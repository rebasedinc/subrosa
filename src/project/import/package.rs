//! The text of the manifest of each member: its package, crates, cfgs, and lints.

use super::{
    APART, Given, Line, Member, Revisions, Text, dep_text, entry_dep, fact_line, given_lints, legacy, line, list_text,
    merge, native_entries, never_built, publish_text, sourced, test_only,
};
use crate::project::cargo::CargoPackage;
use crate::{
    format::{
        cfg::Predicate,
        toml::{key, quote, string_array, tables},
    },
    model::Interner,
    project::{
        Crate, CrateKind,
        cargo::{self, CargoDep, CargoLint, CargoWorkspace, Context, FIELDS, Field, LISTS, Publish},
        rooted,
    },
};
use std::{collections::BTreeMap, fmt::Write as _, path::Path};

/// The manifest of `member`. `flags` holds what the flags of rustc of the root configuration give each crate: their
/// lints, and the cfgs that `--check-cfg` declares. Its last item holds the lints of the root `[lints]`, which cover the
/// member when Cargo gives it the same lints.
pub(super) fn package_text(
    member: &Member<'_>,
    (workspace, repeated): (Option<&CargoWorkspace>, &[&CargoDep]),
    context: &Context<'_>,
    names: &Interner,
    (file, revisions, flags): (&str, &Revisions, Given<'_>),
    text: &mut Text,
    (report, explained): (&mut Vec<Line>, &mut Vec<String>),
) {
    let Some(cargo) = &member.manifest.package else {
        return;
    };
    let mut manifest = Manifest {
        member,
        workspace,
        context,
        names,
        file,
        revisions,
        // The package of `cargo fuzz init` that is the root of its own workspace inherits from that workspace. Native has
        // no such workspace, so the package takes each inherited key as its own.
        own: !context.workspace_dir.as_os_str().is_empty(),
        text,
        report,
        explained,
    };
    manifest.package(cargo);
    manifest.facts();
    manifest.deps(repeated);
    manifest.features();
    crates_text(member, names, file, manifest.text, manifest.report);
    manifest.fuzz();
    manifest.lints(flags);
}

/// The text of the manifest of one member while [`package_text`] writes it. `own` holds for the package of `cargo fuzz
/// init` that is the root of its own workspace.
struct Manifest<'a, 'm, 'c> {
    member: &'a Member<'m>,
    workspace: Option<&'a CargoWorkspace>,
    context: &'a Context<'c>,
    names: &'a Interner,
    file: &'a str,
    revisions: &'a Revisions,
    own: bool,
    text: &'a mut Text,
    report: &'a mut Vec<Line>,
    explained: &'a mut Vec<String>,
}

impl Manifest<'_, '_, '_> {
    /// Writes the `[package]` table of `cargo`, the package of Cargo of the member.
    fn package(&mut self, cargo: &CargoPackage) {
        let Self {
            member,
            workspace,
            context,
            file,
            own,
            ..
        } = *self;
        let (text, report) = (&mut *self.text, &mut *self.report);
        text.item(&["package"]);
        text.push_str("[package]\n");
        text.item(&["package", "name"]);
        writeln!(text, "name = {}", quote(&cargo.name)).unwrap_or_default();
        let defaulted =
            |name: &str| workspace.is_some_and(|workspace| workspace.fields.iter().any(|(field, _)| *field == name));
        for field in FIELDS {
            match cargo.field(field) {
                Some(Field::Own(value)) => {
                    text.item(&["package", field]);
                    writeln!(text, "{field} = {}", quote(value)).unwrap_or_default();
                }
                Some(Field::Inherited) if !own => {}
                Some(Field::Inherited) => {
                    if let Ok(Some(value)) = cargo.inherited(field, context.workspace) {
                        text.item(&["package", field]);
                        writeln!(text, "{field} = {}", quote(&value)).unwrap_or_default();
                    }
                }
                // Native gives each member the defaults of the workspace, and Cargo only to a member that inherits them.
                // So a missing version or edition is written as the default of Cargo.
                None if field == "version" => text.push_str("version = \"0.0.0\"\n"),
                None if field == "edition" => text.push_str("edition = \"2015\"\n"),
                None if defaulted(field) => report.push(line(
                    "SR3004",
                    file,
                    format!("the missing `{field}` of `{}`", cargo.name),
                    "native gives each member the defaults of the workspace",
                )),
                None => {}
            }
        }
        let listed =
            |name: &str| workspace.is_some_and(|workspace| workspace.lists.iter().any(|(list, _)| *list == name));
        for list in LISTS {
            if list == "exclude" && !member.package.include.is_empty() {
                if !member.package.exclude.is_empty() {
                    text.item(&["package", list]);
                    report.push(line(
                        "SR3004",
                        file,
                        "`package.exclude`".to_owned(),
                        "Cargo uses only `include` here",
                    ));
                }
                if listed(list) {
                    text.push_str("exclude = []\n");
                }
                continue;
            }
            match cargo.list(list) {
                Some(Field::Own(items)) => list_text((list, items), (file, "package"), text, report),
                Some(Field::Inherited) if !own => {}
                Some(Field::Inherited) => {
                    let items = context
                        .workspace
                        .and_then(|workspace| workspace.lists.iter().find(|(held, _)| *held == list));
                    if let Some((_, items)) = items {
                        list_text((list, items), (file, "package"), text, report);
                    }
                }
                None if listed(list) => report.push(line(
                    "SR3004",
                    file,
                    format!("the missing `{list}` of `{}`", cargo.name),
                    "native gives each member the defaults of the workspace",
                )),
                None => {}
            }
        }
        // A readme and a license file have no default of the workspace: a member takes the path from its directory.
        if cargo.readme.is_some() {
            text.item(&["package", "readme"]);
        }
        match (&cargo.readme, &member.package.readme) {
            (Some(_), Some(readme)) => writeln!(text, "readme = {}", quote(readme)).unwrap_or_default(),
            (Some(_), None) => text.push_str("readme = false\n"),
            (None, _) => {}
        }
        if let (Some(_), Some(license)) = (&cargo.license_file, &member.package.license_file) {
            text.item(&["package", "license-file"]);
            writeln!(text, "license-file = {}", quote(license)).unwrap_or_default();
        }
        if let Some(links) = &cargo.links {
            text.item(&["package", "links"]);
            writeln!(text, "links = {}", quote(links)).unwrap_or_default();
        }
        if let Some(default_run) = &cargo.default_run {
            let skipped = member.package.crates.iter().any(|krate| {
                krate.kind == CrateKind::Bin
                    && self.names.text(krate.name) == default_run
                    && super::missing_requirement(krate, member.package, self.names).is_some()
            });
            if skipped {
                report.push(line(
                    "SR3004",
                    file,
                    "`package.default-run`".to_owned(),
                    &format!("its binary `{default_run}` requires a missing feature"),
                ));
            } else {
                text.item(&["package", "default-run"]);
                writeln!(text, "default-run = {}", quote(default_run)).unwrap_or_default();
            }
        }
        // Cargo inherits a publication setting only when the member requests it.
        let inherited = workspace.and_then(|workspace| workspace.publish.as_ref());
        match &cargo.publish {
            Some(Field::Own(publish)) => {
                text.item(&["package", "publish"]);
                publish_text(publish, text);
            }
            Some(Field::Inherited) if !own => {}
            Some(Field::Inherited) => {
                if let Some(publish) = context.workspace.and_then(|workspace| workspace.publish.as_ref()) {
                    publish_text(publish, text);
                }
            }
            None if member.package.publish.is_none() && inherited != Some(&Publish::On) => {
                publish_text(&Publish::On, text);
            }
            None if member.package.publish.is_some()
                && inherited.is_some_and(|publish| !matches!(publish, Publish::To(names) if names.is_empty())) =>
            {
                text.push_str("publish = []\n");
            }
            None => {}
        }
        if let Some(kinds) = member.discover {
            for key in ["autolib", "autobins", "autotests", "autobenches", "autoexamples"] {
                text.item(&["package", key]);
            }
            writeln!(
                text,
                "discover = {}",
                string_array(kinds.iter().map(|kind| kind.as_str()))
            )
            .unwrap_or_default();
        }
        if member.cargo_tests {
            text.push_str("test-layout = \"cargo\"\n");
            let what = format!("the test layout of `{}`", cargo.name);
            report.push(legacy(&crate::exec::CARGO_TESTS, file, what, &cargo.name));
        }
        let metadata = cargo.metadata.as_deref();
        text.items(
            &metadata
                .and_then(|metadata| tables("package.metadata", metadata))
                .unwrap_or_default(),
        );
    }

    /// Reports the facts of the manifest of a member that is not the root.
    fn facts(&mut self) {
        let Self { member, file, own, .. } = *self;
        let report = &mut *self.report;
        // `translate` reports the facts of the root manifest, so a root package does not report them again. Cargo reads
        // `[patch]`, `[replace]`, and `[profile]` only in the root manifest, which the package of `cargo fuzz init` that is
        // the root of its own workspace also is. A path or git entry of `[patch.crates-io]` is no fact.
        if !member.dir.is_empty() {
            let why = if own {
                APART
            } else {
                "Cargo reads it only in the root manifest"
            };
            let patched = (member.manifest.patches.iter())
                .filter(|patch| patch.replace.is_none() && patch.source == "crates-io")
                .map(|patch| format!("patch.crates-io.{}", patch.key));
            for fact in member.manifest.facts.iter().cloned().chain(patched) {
                let root_only = ["patch", "replace", "profile"].contains(&fact.split('.').next().unwrap_or_default());
                report.extend(match root_only {
                    true => Some(line("SR3002", file, format!("`{fact}`"), why)),
                    false => fact_line(file, &fact),
                });
            }
            // The domain `fuzz` holds the package alone.
            let workspace = member.manifest.workspace.as_ref().filter(|_| own);
            for (key, entries) in workspace
                .iter()
                .flat_map(|workspace| [("members", &workspace.members), ("exclude", &workspace.exclude)])
            {
                for entry in entries
                    .iter()
                    .filter(|entry| key == "exclude" || !rooted(Path::new(""), entry).is_empty())
                {
                    report.push(line(
                        "SR3002",
                        file,
                        format!("the entry `{entry}` of `workspace.{key}`"),
                        APART,
                    ));
                }
            }
        }
    }

    /// Writes one table of dependencies for each class, with a platform as `when`.
    fn deps(&mut self, repeated: &[&CargoDep]) {
        let Self {
            member,
            context,
            names,
            file,
            revisions,
            own,
            ..
        } = *self;
        let (text, report, explained) = (&mut *self.text, &mut *self.report, &mut *self.explained);
        for (class, cargo_table) in [
            (crate::project::DepClass::Normal, "dependencies"),
            (crate::project::DepClass::Test, "dev-dependencies"),
            (crate::project::DepClass::Build, "build-dependencies"),
        ] {
            let table = class.table();
            let mut entries = text.part();
            let mut deps: Vec<&CargoDep> = member
                .manifest
                .deps
                .iter()
                .filter(|dep| dep.class == Some(class))
                .collect();
            // The table of Cargo of an entry: the table of the class, below the table of its platform, if any.
            fn cargo_path<'d>(dep: &'d CargoDep, table: &'d str) -> Vec<&'d str> {
                match &dep.platform {
                    Some((platform, _)) => vec!["target", platform, table],
                    None => vec![table],
                }
            }
            let mut headers: Vec<Vec<&str>> = Vec::new();
            for path in deps.iter().map(|dep| cargo_path(dep, cargo_table)) {
                if !headers.contains(&path) {
                    headers.push(path);
                }
            }
            // An entry whose platform, such as `cfg(any())`, holds on no target never builds.
            deps.retain(|dep| match &dep.platform {
                Some((platform, condition)) if condition.never() => {
                    let why = "it holds on no target, so the dependency never builds";
                    report.push(line(
                        "SR3004",
                        file,
                        format!("the platform `{platform}` of `{}`", dep.name),
                        why,
                    ));
                    false
                }
                _ => true,
            });
            if !own {
                member_requirements(&deps, member.dir, context, (file, cargo_table), report);
            }
            // Keep declaration order. Only a repeated name needs storage for the other platform entries.
            let mut groups = crate::model::hash::FastMap::default();
            for &dep in &deps {
                groups
                    .entry(dep.name.as_str())
                    .and_modify(|others: &mut Vec<_>| others.push(dep))
                    .or_default();
            }
            for original in deps {
                let Some(others) = groups.remove(original.name.as_str()) else {
                    continue;
                };
                let mut group;
                let group = if others.is_empty() {
                    std::slice::from_ref(original)
                } else {
                    group = std::iter::once(original)
                        .chain(others.iter().copied())
                        .cloned()
                        .collect::<Vec<_>>();
                    if let Some(merged) = merge(&group) {
                        explained.push(original.name.clone());
                        group.clear();
                        group.push(merged);
                    }
                    &group[..]
                };
                let dep = &group[0];
                let shared = cargo::shared(dep, context.workspace);
                let target = cargo::member_of(dep, shared, Path::new(member.dir), context);
                // A dependency of a package on itself names its library, as a test dependency on a crate of the
                // package. Native has no entry for one with no library.
                let library = (member.package.crates.iter())
                    .any(|krate| krate.kind.is_library() && names.text(krate.name) == dep.name);
                if let Some(target) = target.filter(|target| target.dir == member.dir && !library) {
                    let name = &target.name;
                    let features: Vec<String> = (dep.enabled_features(shared).iter())
                        .map(|feature| format!("`{feature}`"))
                        .collect();
                    let what = format!("the dependency of `{name}` on itself, with {}", features.join(", "));
                    let why = "the package has no library, so native has no entry for it, and its tests take the features \
                               of the request";
                    report.push(line("SR3004", file, what, why));
                    explained.push(dep.name.clone());
                    continue;
                }
                // A dependency of a package on itself names its library, whose name can differ from that of the package
                // (servo `net` of `servo-net`).
                let local_crate = |name: &str| {
                    member.package.crates.iter().any(|krate| {
                        (krate.kind.is_library() || dep.artifact.is_some() && krate.kind == CrateKind::Bin)
                            && names.text(krate.name) == name
                    })
                };
                let member_name = target.map(|target| match target.dir == member.dir {
                    true => (dep.name.as_str(), false),
                    false => (target.name.as_str(), local_crate(&target.name)),
                });
                // A Cargo dependency can share the name of a workspace member or a library of this package.
                // An explicit source keeps the external dependency in the native manifest.
                let package = shared.unwrap_or(dep).package.as_deref().unwrap_or(&dep.name);
                let away = target.is_none()
                    && (local_crate(package) || context.members.iter().any(|member| member.name == package));
                // A shared requirement that `[workspace.deps]` cannot hold is written at each use.
                let repeated = |shared: &CargoDep| repeated.iter().any(|held| held.name == shared.name);
                let mut texts: Vec<String> = (group.iter())
                    .map(|dep| match cargo::shared(dep, context.workspace) {
                        // The paths of a shared entry of its own workspace start at the package.
                        shared if away || (own && shared.is_some()) || shared.is_some_and(repeated) => {
                            let from = if own { "" } else { member.dir };
                            let sourced = sourced(dep, shared, (from, member.package.edition));
                            dep_text(
                                (&sourced, member.package.edition),
                                None,
                                None,
                                (file, revisions),
                                report,
                            )
                        }
                        shared => dep_text(
                            (dep, member.package.edition),
                            shared,
                            member_name,
                            (file, revisions),
                            report,
                        ),
                    })
                    .collect();
                // An entry for each platform is a table in an array.
                if texts.len() > 1 {
                    let tables: Vec<String> = (texts.into_iter())
                        .map(|text| match text.as_bytes().first() {
                            Some(b'{') => text,
                            Some(b'[') => format!("{{ features = {text} }}"),
                            Some(b'"') => format!("{{ version = {text} }}"),
                            _ => "{}".to_owned(),
                        })
                        .collect();
                    texts = vec![format!("[{}]", tables.join(", "))];
                }
                // The native entry is the native line of each entry of Cargo that it holds.
                for other in std::iter::once(original).chain(others) {
                    let mut path = cargo_path(other, cargo_table);
                    path.push(&other.name);
                    entries.item(&path);
                }
                writeln!(entries, "{} = {}", key(&dep.name), texts[0]).unwrap_or_default();
            }
            if !entries.is_empty() {
                let headers: Vec<&[&str]> = headers.iter().map(Vec::as_slice).collect();
                text.table(&format!("[{table}]"), &headers, &entries);
            }
        }
    }

    /// Writes the `[features]` table.
    fn features(&mut self) {
        let Self {
            member, names, file, ..
        } = *self;
        let (text, report) = (&mut *self.text, &mut *self.report);
        // Features, in native semantics. Native has no `x?`, so each such feature enables `x` on each
        // platform. Reports features where `x` does not apply on every platform. Also reports test-dependency `x/f`,
        // which native features never reach.
        if !member.package.features.is_empty() {
            text.push_str("\n");
            text.item(&["features"]);
            text.push_str("[features]\n");
            for feature in &member.package.features {
                let name = names.text(feature.name);
                for item in feature.enables.iter().map(|&item| names.text(item)) {
                    if let Some((dep, _)) = item.split_once('/')
                        && test_only(member.package, names, dep)
                    {
                        let why = "native features never reach a test dependency";
                        report.push(line("SR3004", file, format!("`{item}` in feature `{name}`"), why));
                    }
                    if entry_dep(item).is_some_and(|dep| never_built(member.package, names, dep)) {
                        let why = "the dependency holds on no target, so native has no entry of it";
                        report.push(line("SR3004", file, format!("`{item}` in feature `{name}`"), why));
                    }
                }
                for dep in feature
                    .enables
                    .iter()
                    .filter_map(|&item| names.text(item).strip_suffix('?'))
                {
                    let mut entries = (member.package.deps.iter()).filter(|own| names.text(own.name) == dep);
                    if entries.all(|own| own.spec().when.is_some()) {
                        let why = format!(
                            "native enables the feature `{dep}` on each platform, Cargo only where `{dep}` applies"
                        );
                        report.push(line("SR3004", file, format!("`{dep}/…` in feature `{name}`"), &why));
                    }
                }
                let items: Vec<String> = (native_entries(feature, member.package, names).into_iter())
                    .map(quote)
                    .collect();
                text.item(&["features", name]);
                writeln!(text, "{} = [{}]", key(name), items.join(", ")).unwrap_or_default();
            }
        }
    }

    /// Reports each `fuzz` crate, whose corpus can be on this machine only.
    fn fuzz(&mut self) {
        let Self {
            member, names, file, ..
        } = *self;
        let report = &mut *self.report;
        for krate in (member.package.crates.iter()).filter(|krate| krate.kind == CrateKind::Fuzz) {
            let name = names.text(krate.name);
            let why = format!(
                "it is a `fuzz` crate, and `sr test kind:fuzz` replays its corpus `corpus/{name}/`. `cargo fuzz init` makes \
                 git ignore `corpus/`, so the corpus can be on this machine only"
            );
            report.push(line("SR3004", file, format!("the `[[bin]]` `{name}`"), &why));
        }
    }

    /// Writes the cfgs and the lints of the member, with what `flags` gives it.
    fn lints(&mut self, flags: Given<'_>) {
        let Self {
            member,
            workspace,
            context,
            file,
            own,
            ..
        } = *self;
        let (text, report) = (&mut *self.text, &mut *self.report);
        // The root lints cover each crate, but each package declares its own cfgs, also those of `--check-cfg`.
        let (flag_lints, checks, rooted) = flags;
        let lints = given_lints(member, context.workspace);
        let checked: Vec<CargoLint>;
        let declared = match checks.is_empty() {
            true => lints,
            false => {
                let check = CargoLint {
                    tool: None,
                    name: "unexpected_cfgs".to_owned(),
                    level: "warn".to_owned(),
                    priority: None,
                    check_cfg: checks.to_vec(),
                };
                checked = lints.iter().cloned().chain([check]).collect();
                &checked
            }
        };
        cfg_text(declared, &member.manifest.deps, file, text, report);
        match (member.dir.is_empty(), workspace.is_some()) {
            // The `[lints]` of the root manifest of a workspace hold those of its root package.
            (true, true) => {}
            // A lone root package holds its lints and those of the flags.
            (true, false) => lints_text(&flagged(lints, flag_lints), (file, false), text, report),
            // Cargo gives the package of `cargo fuzz init` the lints of its own workspace alone: no lint of the root, and no
            // flag of the configuration of the root, because `cargo fuzz build` sets `RUSTFLAGS`.
            (false, _) if own => {
                if lints != flagged(rooted, flag_lints) {
                    lints_text(lints, (file, true), text, report);
                }
            }
            // The root lints are the lints that Cargo gives the member.
            (false, _) if lints == rooted => {}
            // Cargo gives the member other lints, so it takes none of the root, and holds its own with those of the flags.
            (false, _) => lints_text(&flagged(lints, flag_lints), (file, true), text, report),
        }
    }
}

/// Reports changes to the Cargo requirements of member paths. Groups equal changes in one table.
fn member_requirements(
    deps: &[&CargoDep],
    dir: &str,
    context: &Context<'_>,
    (file, table): (&str, &str),
    report: &mut Vec<Line>,
) {
    use crate::format::semver::VersionReq;

    let mut changes = BTreeMap::<_, Vec<&str>>::new();
    for &dep in deps {
        let shared = cargo::shared(dep, context.workspace);
        let Some(member) = cargo::member_of(dep, shared, Path::new(dir), context) else {
            continue;
        };
        let before = shared.unwrap_or(dep).version.as_deref().unwrap_or("*");
        let after = if member.dir == dir || dep.class == Some(crate::project::DepClass::Test) {
            "*".to_owned()
        } else {
            member.version.to_string()
        };
        if let (Ok(old), Ok(new)) = (VersionReq::parse(before), VersionReq::parse(&after))
            && old != new
        {
            changes
                .entry((old.to_string(), new.to_string()))
                .or_default()
                .push(&dep.name);
        }
    }
    for ((old, new), mut names) in changes {
        names.sort_unstable();
        names.dedup();
        let what = format!("the requirement `{old}` on member paths in `[{table}]`");
        let why = format!("export changes `{old}` to `{new}` for `{}`", names.join("`, `"));
        report.push(line("SR3004", file, what, &why));
    }
}

/// Writes each Cargo target that needs settings. Targets with the same name use kind-qualified tables.
/// The output types of one library share a table.
fn crates_text(member: &Member<'_>, names: &Interner, file: &str, text: &mut Text, report: &mut Vec<Line>) {
    let crates = &member.package.crates;
    let root = |a: &Crate, b: &Crate| a.name == b.name && a.path == b.path && a.kind.matches(b.kind);
    let discovered = |krate: &Crate| member.native.iter().find(|native| root(native, krate));
    // The `doctest` of the root of `krate` that differs from the default: that of its library, as in Cargo.
    let doctest = |krate: &Crate| {
        (crates.iter())
            .find(|library| root(library, krate) && library.doctests())
            .map(|library| library.doctest)
            .filter(|doctest| !doctest)
    };
    // Whether the root of `krate` has `doc = false`: its library or its binary, as in Cargo.
    let undocumented =
        |krate: &Crate| (crates.iter()).any(|other| root(other, krate) && other.kind.documented() && !other.doc);
    // Whether the root of `krate` needs a table: native discovery does not find it as Cargo does.
    let needs = |krate: &Crate| {
        let kinds = crates.iter().filter(|other| root(other, krate)).count();
        let found = kinds == 1 && discovered(krate).is_some_and(|native| native.kind == krate.kind);
        let harness = matches!(krate.kind, CrateKind::Test) != krate.harness;
        let required = krate.requires.iter().any(|&feature| !names.text(feature).contains('/'));
        let untested = krate.test != krate.kind.tests() || doctest(krate).is_some();
        !found
            || !krate.crate_types.0.is_empty()
            || harness
            || untested
            || undocumented(krate)
            || krate.edition != member.package.edition
            || required
    };
    // The path of the target of Cargo of `krate`: its table, and its index in an array of tables. `None` for a target
    // that Cargo discovers.
    let cargo_target = |krate: &Crate| {
        let table = |kind: CrateKind| match kind {
            CrateKind::Bin | CrateKind::Test | CrateKind::Bench | CrateKind::Example => Some(kind.as_str()),
            kind if kind.is_library() => Some("lib"),
            _ => None,
        };
        let wanted = table(krate.kind)?;
        let (name, path) = (names.text(krate.name), names.text(krate.path));
        let targets = member
            .manifest
            .targets
            .iter()
            .filter(|cargo| table(cargo.kind) == Some(wanted));
        let index = (targets.enumerate())
            .find(|(_, cargo)| {
                wanted == "lib" || cargo.name.as_deref() == Some(name) || cargo.path.as_deref() == Some(path)
            })
            .map(|(index, _)| index)?;
        Some(match wanted {
            "lib" => vec![wanted.to_owned()],
            _ => vec![wanted.to_owned(), index.to_string()],
        })
    };
    let mut tables = Vec::new();
    let mut counts = BTreeMap::<&str, usize>::new();
    for (index, krate) in crates.iter().enumerate() {
        if crates[..index].iter().any(|earlier| root(earlier, krate)) {
            continue;
        }
        if let Some(feature) = super::missing_requirement(krate, member.package, names) {
            let what = format!("the `{}` target `{}`", krate.kind.as_str(), names.text(krate.name));
            let why =
                format!("its `required-features` names the missing feature `{feature}`, so Cargo skips this target");
            report.push(line("SR3004", file, what, &why));
            continue;
        }
        let kinds: Vec<&str> = (crates.iter())
            .filter(|other| root(other, krate))
            .map(|other| other.kind.as_str())
            .collect();
        let edition = krate.edition != member.package.edition;
        // Native `requires` names features of this package. Cargo also takes `x/f`, a feature of a dependency (wasmtime).
        let (requires, dependency): (Vec<&str>, Vec<&str>) = (krate.requires.iter())
            .map(|&feature| names.text(feature))
            .partition(|feature| !feature.contains('/'));
        for feature in dependency {
            let what = format!("`{feature}` in the `required-features` of `{}`", names.text(krate.name));
            let why = "native `requires` names features of this package, so the crate also builds where the dependency \
                       lacks the feature";
            report.push(line("SR3004", file, what, why));
        }
        if !needs(krate) {
            continue;
        }
        let mut keys = text.part();
        let target = cargo_target(krate);
        // Makes the next key the native line of the key `cargo` of the target.
        let from = |keys: &mut Text, cargo: &str| {
            if let Some(target) = &target {
                keys.item(&[&target[..], &[cargo.to_owned()]].concat());
            }
        };
        let name = names.text(krate.name);
        *counts.entry(name).or_default() += 1;
        if discovered(krate).is_none() {
            let path = names.text(krate.path);
            from(&mut keys, "path");
            writeln!(keys, "path = {}", quote(path)).unwrap_or_default();
        }
        if let Some(typed) = crates
            .iter()
            .find(|other| root(krate, other) && !other.crate_types.0.is_empty())
        {
            from(&mut keys, "crate-type");
            writeln!(keys, "crate-type = {}", string_array(&typed.crate_types.0)).unwrap_or_default();
        }
        if edition {
            from(&mut keys, "edition");
            writeln!(keys, "edition = {}", quote(krate.edition.as_str())).unwrap_or_default();
        }
        let harness = matches!(krate.kind, CrateKind::Test) != krate.harness;
        if matches!(krate.kind, CrateKind::Test | CrateKind::Bench) && harness {
            from(&mut keys, "harness");
            writeln!(keys, "harness = {}", krate.harness).unwrap_or_default();
        }
        // A crate that `cargo test` does not test keeps out of `sr test`.
        if krate.test != krate.kind.tests() {
            from(&mut keys, "test");
            writeln!(keys, "test = {}", krate.test).unwrap_or_default();
        }
        if let Some(doctest) = doctest(krate) {
            from(&mut keys, "doctest");
            writeln!(keys, "doctest = {doctest}").unwrap_or_default();
        }
        // A crate that `cargo doc` does not document keeps out of `sr doc`.
        if undocumented(krate) {
            from(&mut keys, "doc");
            keys.push_str("doc = false\n");
        }
        if !requires.is_empty() {
            from(&mut keys, "required-features");
            writeln!(keys, "requires = {}", string_array(requires)).unwrap_or_default();
        }
        tables.push((name, kinds, keys, target));
    }
    for (name, kinds, keys, target) in tables {
        text.push_str("\n");
        if let Some(target) = &target {
            text.item(target);
        }
        let qualified = counts[name] > 1;
        if qualified {
            writeln!(text, "[crates.{}]", quote(&format!("{}:{name}", kinds[0]))).unwrap_or_default();
        } else {
            writeln!(text, "[crates.{}]", key(name)).unwrap_or_default();
        }
        match &kinds[..] {
            [_] if qualified => {}
            [kind] => writeln!(text, "kind = {}", quote(kind)).unwrap_or_default(),
            _ => {
                writeln!(text, "kind = {}", string_array(&kinds)).unwrap_or_default();
            }
        }
        text.append(&keys);
    }
    let condition = |predicate: &Predicate| quote(&format!("cfg({predicate})"));
    let sets = member
        .converted
        .iter()
        .flat_map(|converted| converted.sets.iter().map(move |ui| (&converted.krate, ui)));
    for (krate, ui) in sets {
        let set = &ui.set;
        writeln!(text, "\n[crates.{}]\nkind = \"ui\"", key(&ui.name)).unwrap_or_default();
        for (name, entries) in [("fail", &set.fail), ("pass", &set.pass)] {
            let entries: Vec<String> = (entries.iter())
                .map(|(path, when)| match when {
                    Some(when) => format!("{{ path = {}, when = {} }}", quote(path), condition(when)),
                    None => quote(path),
                })
                .collect();
            if !entries.is_empty() {
                writeln!(text, "{name} = [{}]", entries.join(", ")).unwrap_or_default();
            }
        }
        if !set.requires.is_empty() {
            list_text(("requires", &set.requires), (file, "crates"), text, report);
        }
        for (name, predicate) in [("when", &set.when), ("ignore", &set.ignore)] {
            if let Some(predicate) = predicate {
                writeln!(text, "{name} = {}", condition(predicate)).unwrap_or_default();
            }
        }
        writeln!(
            text,
            "replaces = {{ crate = {}, test = {} }}",
            quote(krate),
            quote(&ui.test)
        )
        .unwrap_or_default();
    }
}

/// Write the names and values that Cargo passes to `--check-cfg`.
fn cfg_text(lints: &[CargoLint], deps: &[CargoDep], file: &str, text: &mut Text, report: &mut Vec<Line>) {
    let cfgs = cargo::cfgs(lints, deps, |entry, why| {
        report.push(line("SR3002", file, format!("`check-cfg = {entry}`"), why));
    });
    let checked = cargo::cfgs(lints, &[], |_, _| {});
    for (name, _) in cfgs
        .iter()
        .filter(|(name, _)| !checked.iter().any(|(known, _)| known == name))
    {
        let why = "a platform reads it, and native declares each custom cfg of a condition";
        report.push(line("SR3004", file, format!("`{name}` in `[cfg]`"), why));
    }
    if !cfgs.is_empty() {
        text.push_str("\n");
        for lints in [&["lints"][..], &["workspace", "lints"]] {
            text.item(&[lints, &["rust", "unexpected_cfgs"]].concat());
        }
        text.push_str("[cfg]\n");
    }
    for (name, values) in cfgs {
        writeln!(text, "{} = {}", key(&name), string_array(values)).unwrap_or_default();
    }
}

/// The lints `lints` with those of the flags of rustc `flags`, which win over a lint of the same tool and name, as the
/// last flag on the command line of rustc wins.
pub(super) fn flagged(lints: &[CargoLint], flags: &[CargoLint]) -> Vec<CargoLint> {
    let same = |a: &CargoLint, b: &CargoLint| (&a.tool, &a.name) == (&b.tool, &b.name);
    (lints.iter())
        .filter(|lint| !flags.iter().any(|flag| same(flag, lint)))
        .chain(flags)
        .cloned()
        .collect()
}

/// `[lints]`: rustc lints at the top, and tool lints in their tables. With `apart`, `workspace = false` comes first: the
/// member takes no lint of the root.
pub(super) fn lints_text(lints: &[CargoLint], (file, apart): (&str, bool), text: &mut Text, report: &mut Vec<Line>) {
    let mut tables: BTreeMap<&str, Text> = BTreeMap::new();
    if apart {
        let table = tables.entry("").or_insert_with(|| text.part());
        writeln!(table, "workspace = false").unwrap_or_default();
    }
    for lint in lints {
        let tool = lint.tool.as_deref().unwrap_or("");
        if !matches!(tool, "" | "clippy" | "rustdoc") {
            report.push(line(
                "SR3002",
                file,
                format!("lints of `{tool}`"),
                "native lints cover rustc, clippy, and rustdoc",
            ));
            continue;
        }
        let entry = match lint.priority {
            Some(priority) => format!("{{ level = {}, priority = {priority} }}", quote(&lint.level)),
            None => quote(&lint.level),
        };
        // The lint of a member or of a root package, and that of the workspace.
        let table = tables.entry(tool).or_insert_with(|| text.part());
        for lints in [&["lints"][..], &["workspace", "lints"]] {
            table.item(&[lints, &[if tool.is_empty() { "rust" } else { tool }, &lint.name]].concat());
        }
        writeln!(table, "{} = {entry}", key(&lint.name)).unwrap_or_default();
    }
    for (tool, entries) in tables {
        let (header, cargo) = match tool {
            "" => ("[lints]".to_owned(), "rust"),
            tool => (format!("[lints.{tool}]"), tool),
        };
        let from = [&["lints", cargo][..], &["workspace", "lints", cargo]];
        // The header of the rust table of Cargo is also that of its `[lints]`.
        let tables: &[&[&str]] = match tool {
            "" => &[from[0], from[1], &["lints"], &["workspace", "lints"]],
            _ => &from,
        };
        text.table(&header, tables, &entries);
    }
}
