//! The keys of the configuration of Cargo that the root manifest takes: the toolchain, the environment, the registries, and the cache policy.

use super::table;
use super::{CargoFile, Lines, Text, Toolchain, line, outside, setting, words};
use crate::{
    format::toml::{Array, Document, Table, Value, key, quote},
    model::hash::FastSet,
    project::rooted,
    source::CRATES_IO,
};
use std::{fmt::Write as _, path::Path};

/// The single built-in target of the project. A trial or import must stop when the setting needs another form.
pub(super) fn default_target<'d>(
    file: &str,
    document: &'d Document<'_>,
) -> Result<Option<&'d str>, crate::engine::Failure> {
    let Some(node) = document
        .table(document.root(), "build")
        .ok()
        .flatten()
        .and_then(|build| document.get(build, "target"))
    else {
        return Ok(None);
    };
    let value = match &node.value {
        Value::Array(array) if document.items(array).len() == 1 => document.items(array).next().map(|item| &item.value),
        value => Some(value),
    };
    match value {
        Some(Value::String(target)) if crate::project::read::target_name(target) => Ok(Some(target)),
        _ => Err(vec![
            crate::diagnostic::Diagnostic::error("SR3002", format!("{file}: `build.target` needs one built-in target"))
                .help("set `build.target` to a built-in target name before import"),
        ]),
    }
}

/// `[toolchain]` from the toolchain file of the root directory `root`, as rustup reads it.
pub(super) fn toolchain_text(toolchain: &Toolchain<'_>, root: &Path, text: &mut Text, lines: &mut Lines<'_>) {
    let document = match toolchain {
        Toolchain::Channel(channel) => {
            write!(text, "\n[toolchain]\nchannel = {}\n", quote(channel)).unwrap_or_default();
            return;
        }
        Toolchain::Document(document) => document,
    };
    let Ok(Some(table)) = document.table(document.root(), "toolchain") else {
        return;
    };
    let mut body = text.part();
    for (name, node) in document.entries(table) {
        match (&*name.name, &node.value) {
            ("channel", Value::String(channel)) => {
                body.item_of(CargoFile::Toolchain, &["toolchain", "channel"]);
                writeln!(body, "channel = {}", quote(channel)).unwrap_or_default();
            }
            // rustup installs each target and each component beside the host. Native `std` holds the targets in each
            // view, with no effect on resolution, because native `targets` closes the target set.
            // Each view holds each component too. The export writes both back.
            (key @ ("targets" | "components"), Value::Array(array)) => {
                let texts: Option<Vec<String>> = (document.items(array))
                    .map(|item| match &item.value {
                        Value::String(text) => Some(quote(text)),
                        _ => None,
                    })
                    .collect();
                match texts {
                    // rustup takes a name twice, and the native loader refuses it (SR1003): each name comes once.
                    Some(mut texts) => {
                        let mut seen = FastSet::default();
                        texts.retain(|text| seen.insert(text.clone()));
                        body.item_of(CargoFile::Toolchain, &["toolchain", key]);
                        let native = if key == "targets" { "std" } else { key };
                        writeln!(body, "{native} = [{}]", texts.join(", ")).unwrap_or_default();
                    }
                    None => lines.push("SR3002", &["toolchain", key], "rustup reads an array of strings"),
                }
            }
            // The line of the `path` of a local toolchain gives the machine key of the channel of the build role, with the
            // path from the directory of the file, as rustup reads it.
            ("path", Value::String(path)) => {
                let channel = (document.get(table, "channel"))
                    .and_then(|node| match &node.value {
                        Value::String(channel) => Some(channel.to_string()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "stable".to_owned());
                let path = crate::sys::fs::normal(&root.join(&**path)).display().to_string();
                let value = format!("{} = {}", key(&channel), quote(&path));
                if let Some(row) = table::toolchain(&["toolchain", "path"]) {
                    lines.row(&["toolchain", "path"], row, Some(&value));
                }
            }
            (key, value) => match table::toolchain(&["toolchain", key]) {
                Some(row) => {
                    let value = match value {
                        Value::String(text) => Some(quote(text)),
                        _ => None,
                    };
                    lines.row(&["toolchain", key], row, value.as_deref());
                }
                None => lines.push("SR3002", &["toolchain", key], "rustup has no such key"),
            },
        }
    }
    if !body.is_empty() {
        text.push_str("\n");
        text.item_of(CargoFile::Toolchain, &["toolchain"]);
        text.push_str("[toolchain]\n");
        text.append(&body);
    }
}

/// The `[env]` of the root. A relative value names a path below the root.
/// Entries outside the root stay in the environment of subrosa.
pub(super) fn env_text(document: &Document<'_>, text: &mut Text, lines: &mut Lines<'_>) {
    let Some(node) = document.get(document.root(), "env") else {
        return;
    };
    let Value::Table(env) = &node.value else {
        lines.push("SR3002", &["env"], "Cargo reads a table for `env`");
        return;
    };
    let mut body = String::new();
    for (name, node) in document.entries(env) {
        let name = &*name.name;
        let path = ["env", name];
        if (lines.shadowed)(&path) {
            continue;
        }
        if table::TARGET_DIR.contains(&name) {
            lines.push(
                "SR3002",
                &path,
                "Cargo sets this variable only for child processes. Subrosa reserves the name and omits the value",
            );
            continue;
        }
        if !lines.project {
            lines.machine(&path, &format!("set `{name}` in the environment of subrosa"));
            continue;
        }
        let Some((value, relative)) = env_value(document, (name, &node.value), lines) else {
            continue;
        };
        let normal = rooted(Path::new(""), &value);
        if relative && outside(&value) {
            lines.push("SR3002", &path, "the path must stay inside the workspace");
        } else if relative {
            // Cargo preserves the final separator for an empty value and the final dot for `.`.
            let path = if normal.is_empty() && !value.is_empty() {
                "."
            } else {
                &normal
            };
            writeln!(body, "{} = {{ path = {} }}", key(name), quote(path)).unwrap_or_default();
        } else {
            writeln!(body, "{} = {}", key(name), quote(&value)).unwrap_or_default();
        }
    }
    if !body.is_empty() {
        write!(text, "\n[env]\n{body}").unwrap_or_default();
    }
}

/// The string and relative flag of a Cargo environment entry. Reports each field that native cannot keep.
fn env_value(
    document: &Document<'_>,
    (name, value): (&str, &Value<'_>),
    lines: &mut Lines<'_>,
) -> Option<(String, bool)> {
    let mut relative = false;
    let value = match value {
        Value::String(value) => Some(&**value),
        Value::Table(entry) => {
            for (key, _) in document.entries(entry) {
                if !matches!(&*key.name, "value" | "relative" | "force") {
                    lines.push("SR3002", &["env", name, &key.name], "Cargo has no such key");
                }
            }
            for field in ["force", "relative"] {
                match document.get(entry, field).map(|node| &node.value) {
                    None => {}
                    Some(Value::Boolean(flag)) if field == "relative" => relative = *flag,
                    Some(Value::Boolean(_)) => lines.push(
                        "SR3004",
                        &["env", name, field],
                        "each native entry always holds, also when the shell sets the variable",
                    ),
                    Some(_) => {
                        lines.push(
                            "SR3002",
                            &["env", name, field],
                            &format!("Cargo reads a boolean for `{field}`"),
                        );
                        return None;
                    }
                }
            }
            document.string(entry, "value").ok().flatten()
        }
        _ => None,
    };
    match value {
        Some(value) => Some((value.to_owned(), relative)),
        None => {
            lines.push("SR3002", &["env", name], "Cargo reads a string value for this variable");
            None
        }
    }
}

/// The registries of the Cargo configuration. `[registries]` becomes the root `[registries]`: each registry with the
/// sparse index of its `index`. Source replacements and credential providers are machine policy in subrosa. Import never
/// writes them. The report gives the exact machine configuration line (SR3006). The report names each other table.
/// The publish-age keys go to [`policy_text`]. A file outside the root gives no line for a registry that is not in
/// `used`, the registries that the project uses: it changes no build of the project.
pub(super) fn registries_text(document: &Document<'_>, used: &[String], text: &mut Text, lines: &mut Lines<'_>) {
    let registries = document.table(document.root(), "registries").ok().flatten();
    let indexes: Vec<(String, String)> = (registries.into_iter())
        .flat_map(|registries| document.entries(registries))
        .filter_map(|(name, node)| match &node.value {
            Value::Table(registry) => Some((
                name.name.to_string(),
                sparse(document, &name.name, registry)?.to_owned(),
            )),
            _ => None,
        })
        .collect();
    let mut vendor = None;
    for (table, node) in document.entries(document.root()) {
        // The translation writes `[profile]`, `[patch]`, and `paths` of the root. Those of another file
        // are no project policy.
        match &*table.name {
            "env" => continue,
            "profile" | "patch" | "paths" if lines.project => continue,
            // Cargo joins the `paths` of each file, so no file of higher precedence shadows it.
            "paths" => {
                let line = line("SR3002", lines.file, "`paths`".to_owned(), table::ROOT_PATCH);
                lines.report.push(line);
                continue;
            }
            _ => {}
        }
        let entries = match &node.value {
            Value::Table(entries) if table::below(&[&table.name]) => entries,
            _ => {
                setting(document, &[&table.name], node, lines);
                continue;
            }
        };
        for (name, node) in document.entries(entries) {
            let path = [&*table.name, &*name.name];
            match (path, &node.value) {
                (["registry", "global-min-publish-age"], _) => {}
                (["resolver" | "unstable", "feature-unification"], _) if lines.project => {}
                (["resolver" | "unstable", "feature-unification"], _) => {
                    lines.push(
                        "SR3002",
                        &path,
                        "the import takes feature unification from the configuration of the workspace root",
                    );
                }
                // It only lets a profile select a backend.
                (["unstable", "codegen-backend"], _) => {}
                (["registries", name], _) if !lines.project && !used.iter().any(|used| used == name) => {}
                (["alias", _], value) if let Some(row) = table::config(&path) => {
                    lines.alias(&path, row, words(document, value));
                }
                (["registries", name], Value::Table(registry)) => registry_keys(document, (name, registry), lines),
                // The translation takes the flags of rustc and the lints of the root.
                (["build", "rustdocflags" | "rustflags" | "target" | "warnings"], _) if lines.project => {}
                (["build", "target"], _) => lines.machine(&path, "pass `--target <name>` to the command"),
                (["target", platform], Value::Table(keys)) if lines.project => {
                    for (key, node) in document.entries(keys) {
                        if !matches!(&*key.name, "rustflags" | "linker" | "runner") {
                            setting(document, &["target", platform, &key.name], node, lines);
                        }
                    }
                }
                (["source", name], Value::Table(source)) => {
                    if document.string(source, "replace-with").ok().flatten().is_some() {
                        replaced(document, (entries, name), &indexes, (lines, &mut vendor));
                    }
                }
                (["unstable", "build-std"], Value::Array(array)) if only(document, array, &["core", "alloc"]) => lines
                    .push(
                        "SR3008",
                        &path,
                        "subrosa builds both from `rust-src` for a target that has no published library",
                    ),
                (["unstable", "build-std-features"], Value::Array(array))
                    if only(document, array, &["compiler-builtins-mem"]) =>
                {
                    lines.push(
                        "SR3008",
                        &path,
                        "subrosa selects it for a library that it builds, when the target has no C library",
                    );
                }
                // Each build ignores the flags of rustc that a source outside the root gives, as `RUSTFLAGS`.
                (["build", "rustflags"], _)
                    if !lines.project
                        && let Some(row) = table::variable("RUSTFLAGS") =>
                {
                    lines.row(&path, row, None);
                }
                _ => setting(document, &path, node, lines),
            }
        }
    }
    if lines.project && !indexes.is_empty() {
        text.push_str("\n[registries]\n");
        for (name, url) in &indexes {
            writeln!(text, "{} = {{ index = {} }}", key(name), quote(url)).unwrap_or_default();
        }
    }
    if let Some(dir) = vendor {
        writeln!(text, "\n[vendor]\ndir = {}", quote(&dir)).unwrap_or_default();
    }
}

/// Whether each item of `array` is one of `known`.
fn only(document: &Document<'_>, array: &Array, known: &[&str]) -> bool {
    (document.items(array)).all(|item| matches!(&item.value, Value::String(text) if known.contains(&&**text)))
}

/// The sparse index of the registry `name` of the Cargo configuration, which `[registries]` takes. crates.io has none.
pub(super) fn sparse<'d>(document: &'d Document<'_>, name: &str, registry: &'d Table<'_>) -> Option<&'d str> {
    let url = document.string(registry, "index").ok().flatten()?;
    (url.starts_with("sparse+") && name != CRATES_IO).then_some(url)
}

/// Reports each key of the registry `name` of the Cargo configuration that the root `[registries]` does not take.
fn registry_keys(document: &Document<'_>, (name, registry): (&str, &Table<'_>), lines: &mut Lines<'_>) {
    for (key, node) in document.entries(registry) {
        let path = ["registries", name, &key.name];
        match &*key.name {
            "min-publish-age" => {}
            "index" if lines.project && sparse(document, name, registry).is_some() => {}
            "index" if let Some(url) = sparse(document, name, registry) => {
                let entry = format!("{} = {{ index = {} }}", self::key(name), quote(url));
                let why =
                    format!("subrosa names each registry in the project: add `{entry}` to the root `[registries]`");
                lines.push("SR3002", &path, &why);
            }
            // Cargo reads the provider of crates.io from `[registry]`, and its index only from a source replacement.
            "index" | "credential-provider" if name == CRATES_IO => {
                lines.push("SR3002", &path, "it has no native home")
            }
            "index" => lines.push("SR3002", &path, table::SPARSE),
            _ => setting(document, &path, node, lines),
        }
    }
}

/// Reports the `[source]` replacement of `name` in `sources`. Gives the machine line for the sparse index at the end
/// of its `replace-with` chain. Uses key `index` for crates.io, or `registries.<name>.mirror` for a registry in
/// `indexes`. A vendored source below the root becomes the root `[vendor] dir`, which it gives to `vendor`.
/// Another vendored source, an index over git, and a chain that ends nowhere are named.
fn replaced(
    document: &Document<'_>,
    (sources, name): (&Table<'_>, &str),
    indexes: &[(String, String)],
    (lines, vendor): (&mut Lines<'_>, &mut Option<String>),
) {
    let path = ["source", name, "replace-with"];
    let source = |name: &str| document.table(sources, name).ok().flatten();
    let field = |table, key: &str| document.string(table, key).ok().flatten();
    let index = |url: &str| crate::source::Location::parse(url);
    // The registry that the source is: crates.io, or a registry of `[registries]` at its index.
    let registry = match (name, source(name).and_then(|table| field(table, "registry"))) {
        (CRATES_IO, _) => Some(CRATES_IO.to_owned()),
        (_, Some(url)) => (indexes.iter())
            .find(|(_, other)| index(other) == index(url))
            .map(|(registry, _)| registry.clone()),
        (_, None) => None,
    };
    let Some(registry) = registry else {
        let why = "subrosa replaces only crates.io and a registry of `[registries]`";
        return lines.push("SR3002", &path, why);
    };
    // Cargo follows `replace-with` from source to source, and takes a name that `[source]` lacks as a registry of
    // `[registries]`. A chain longer than `[source]` is a cycle.
    let mut at = name.to_owned();
    for _ in 0..=document.entries(sources).count() {
        let Some(table) = source(&at) else {
            let Some((_, url)) = indexes.iter().find(|(registry, _)| *registry == at) else {
                break;
            };
            return lines.machine(&path, &mirror(&registry, url));
        };
        if let Some(next) = field(table, "replace-with") {
            at = next.to_owned();
            continue;
        }
        let (code, why) = match field(table, "registry") {
            Some(url) if url.starts_with("sparse+") => return lines.machine(&path, &mirror(&registry, url)),
            Some(_) => ("SR3002", table::SPARSE),
            None => match ["directory", "local-registry"].iter().find_map(|key| field(table, key)) {
                Some(_) if !lines.project => (
                    "SR3002",
                    "subrosa reads a vendored source only from the root `[vendor] dir`",
                ),
                // Cargo reads the directory relative to the root, as `[vendor] dir` is.
                Some(dir)
                    if Path::new(dir)
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_))) =>
                {
                    *vendor = Some(dir.to_owned());
                    let why = format!(
                        "it becomes the root `[vendor] dir = {}`: run `sr vendor` once to write the sources of the \
                         lock there in the layout of subrosa",
                        quote(dir)
                    );
                    return lines.push("SR3004", &path, &why);
                }
                Some(_) => ("SR3002", "the root `[vendor] dir` names a directory below the root"),
                None => ("SR3002", table::GIT_SOURCE),
            },
        };
        return lines.push(code, &path, why);
    }
    lines.push("SR3002", &path, "its `replace-with` chain names no source that ends it");
}

/// The step of the machine that reads the index of `registry` from the sparse index at `url`: the line of the key
/// `index` for crates.io, else of `registries.<name>.mirror`.
fn mirror(registry: &str, url: &str) -> String {
    let key = match registry {
        CRATES_IO => "index".to_owned(),
        registry => format!("registries.{registry}.mirror"),
    };
    format!("add `{key} = {}` to the machine config file", quote(url))
}

/// Cargo takes features from unselected members only with its active workspace unification setting.
pub(super) fn workspace_features(document: &Document<'_>, lines: &mut Lines<'_>) -> bool {
    let key = "feature-unification";
    let entry = |table| {
        let table = document.table(document.root(), table).ok()??;
        Some(&document.get(table, key)?.value)
    };
    match entry("unstable") {
        Some(Value::Boolean(true)) => {}
        Some(Value::Boolean(false)) | None => return false,
        _ => {
            lines.push("SR3002", &["unstable", key], "Cargo reads a boolean for this switch");
            return false;
        }
    }
    match entry("resolver") {
        Some(Value::String(mode)) if mode == "workspace" => return true,
        Some(Value::String(mode)) if mode == "selected" => {}
        None => {}
        Some(Value::String(mode)) if mode == "package" => lines.push(
            "SR3004",
            &["resolver", key],
            "run a separate build for each package to keep Cargo's per-package feature sets",
        ),
        _ => lines.push(
            "SR3002",
            &["resolver", key],
            "Cargo accepts `selected`, `workspace`, or `package`",
        ),
    }
    false
}

/// `[policy]` from the publish-age keys of the Cargo configuration: `registry.global-min-publish-age`
/// and `registries.<name>.min-publish-age`. The root span is the largest span. A registry at "0" becomes an exception.
/// A file outside the root gives no line for a registry that is not in `used`.
pub(super) fn policy_text(document: &Document<'_>, used: &[String], text: &mut String, lines: &mut Lines<'_>) {
    let span = |table: &Table<'_>, key: &str| document.string(table, key).ok().flatten().map(cargo_span);
    // Each span by its registry, `None` for the global key.
    let mut spans = Vec::new();
    let global = (document.table(document.root(), "registry").ok().flatten())
        .and_then(|table| span(table, "global-min-publish-age"));
    spans.extend(global.map(|span| (None, span)));
    if let Ok(Some(registries)) = document.table(document.root(), "registries") {
        for (name, node) in document.entries(registries) {
            if let Value::Table(table) = &node.value
                && (lines.project || used.iter().any(|used| *used == *name.name))
                && let Some(span) = span(table, "min-publish-age")
            {
                spans.push((Some(&*name.name), span));
            }
        }
    }
    if spans.is_empty() {
        return;
    }
    let largest = (spans.iter())
        .filter_map(|(_, span)| span.map(|(seconds, _)| seconds))
        .max()
        .unwrap_or_default();
    let mut exempt = Vec::new();
    for &(registry, span) in &spans {
        let why = match span {
            _ if !lines.project => Some(("SR3002", table::PUBLISH_AGE)),
            None => Some(("SR3002", "Cargo reads no such span")),
            Some((_, false)) => Some(("SR3004", "a native span counts whole minutes, and a month whole days")),
            Some((0, _)) => {
                exempt.extend(registry);
                None
            }
            Some((seconds, _)) if seconds != largest => Some((
                "SR3004",
                "one span holds for each registry, so the import takes the largest",
            )),
            Some(_) => None,
        };
        if let Some((code, why)) = why {
            let path: &[&str] = match registry {
                Some(name) => &["registries", name, "min-publish-age"],
                None => &["registry", "global-min-publish-age"],
            };
            lines.push(code, path, why);
        }
    }
    if !lines.project {
        return;
    }
    let minutes = largest / 60;
    let (count, unit) = [(10_080, "week"), (1_440, "day"), (60, "hour"), (1, "minute")]
        .into_iter()
        .find(|(size, _)| minutes % size == 0)
        .map_or((0, ""), |(size, unit)| (minutes / size, unit));
    let age = match count {
        0 => "0".to_owned(),
        1 => format!("1 {unit}"),
        _ => format!("{count} {unit}s"),
    };
    writeln!(text, "min-publish-age = {}", quote(&age)).unwrap_or_default();
    for registry in exempt {
        let entry = format!("registry = {}\nreason = \"imported\"", quote(registry));
        write!(text, "\n[[policy.allow.publish-age]]\n{entry}\n").unwrap_or_default();
    }
}

/// A Cargo span: `"0"`, or a number, optional space, and unit from `second` through `month`, with optional `s`. Gives
/// seconds rounded up to whole minutes, or whole days for months. Also reports whether the result is exact. A month
/// is 2,629,746 s, as Cargo counts it.
fn cargo_span(text: &str) -> Option<(u64, bool)> {
    if text == "0" {
        return Some((0, true));
    }
    let digits = text.find(|c: char| !c.is_ascii_digit())?;
    let (count, unit) = text.split_at(digits);
    let unit = unit.strip_prefix(' ').unwrap_or(unit);
    let (size, step) = match unit.strip_suffix('s').unwrap_or(unit) {
        "second" => (1, 60),
        "minute" => (60, 60),
        "hour" => (3_600, 60),
        "day" => (86_400, 60),
        "week" => (604_800, 60),
        "month" => (2_629_746, 86_400),
        _ => return None,
    };
    let seconds = count.parse::<u64>().ok()?.checked_mul(size)?;
    let rounded = seconds.div_ceil(step).checked_mul(step)?;
    Some((rounded, rounded == seconds))
}
