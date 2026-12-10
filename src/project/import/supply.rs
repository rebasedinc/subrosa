//! Migrates supply-chain policy from cargo-deny and cargo-audit into the native root policy.

use super::{Line, line};
use crate::format::toml::{self, Document, Node, Table, Value, quote};
use std::fmt::Write as _;

pub(super) const DENY: [&str; 4] = ["deny.toml", ".deny.toml", ".cargo/deny.toml", ".config/deny.toml"];
pub(super) const AUDIT: &str = ".cargo/audit.toml";

/// The converted policy and each source key that still needs a decision.
pub(super) fn convert(inputs: [Option<(&str, &[u8])>; 2]) -> (String, Vec<Line>) {
    let mut text = String::from("\n[policy.supply-chain]\nregistry-advisories-only = true\n");
    let mut report = Vec::new();
    let mut exceptions = Vec::new();
    let mut skipped = Vec::new();
    for (file, bytes) in inputs.into_iter().flatten() {
        let Ok(doc) = toml::parse(bytes) else {
            report.push(line(
                "SR3003",
                file,
                "the policy file".into(),
                "correct the invalid TOML and import the policy again",
            ));
            continue;
        };
        if file != AUDIT {
            text.push_str("skip-forwarded-duplicates = true\n");
            let supplied = |section, key| {
                doc.table(doc.root(), section)
                    .ok()
                    .flatten()
                    .and_then(|t| doc.get(t, key))
                    .is_some()
            };
            for (section, key, native, fallback) in [
                ("advisories", "yanked", "yanked", "warn"),
                ("advisories", "unused-ignored-advisory", "unused-advisories", "warn"),
                ("advisories", "unmaintained", "unmaintained", "workspace"),
                ("advisories", "unsound", "unsound", "workspace"),
                ("bans", "multiple-versions", "duplicates", "warn"),
                ("sources", "unknown-registry", "unknown-registries", "warn"),
                ("sources", "unknown-git", "unknown-git", "warn"),
                ("licenses", "unused-license-exception", "unused-licenses", "warn"),
                ("licenses", "unused-allowed-license", "unused-allowed-licenses", "warn"),
            ] {
                if !supplied(section, key) {
                    writeln!(text, "{native} = {}", quote(fallback)).unwrap_or_default();
                }
            }
            if !supplied("licenses", "confidence-threshold") {
                text.push_str("license-confidence = 0.8\n");
            }
            if !supplied("licenses", "allow") {
                item(&mut text, "licenses", &[]);
            }
        }
        for (section, node) in doc.entries(doc.root()) {
            let Value::Table(table) = &node.value else {
                report.push(unconverted(file, &section.name));
                continue;
            };
            for (key, value) in doc.entries(table) {
                let path = format!("{}.{}", section.name, key.name);
                let field = |key: &str| doc.string(table, key).ok().flatten();
                let converted = match (file != AUDIT, section.name.as_ref(), key.name.as_ref()) {
                    (true, "graph", "targets") => {
                        if let Value::Array(arr) = &value.value {
                            doc.items(arr)
                                .map(|n| match &n.value {
                                    Value::String(t) => Some(t.as_ref()),
                                    Value::Table(t) if doc.entries(t).count() == 1 => {
                                        doc.string(t, "triple").ok().flatten()
                                    }
                                    _ => None,
                                })
                                .collect::<Option<Vec<_>>>()
                                .map(|targets| item(&mut text, "targets", &targets))
                        } else {
                            None
                        }
                    }
                    (true, "graph", "all-features" | "no-default-features") => match value.value {
                        Value::Boolean(b) => {
                            writeln!(text, "{} = {b}", key.name).unwrap_or_default();
                            Some(())
                        }
                        _ => None,
                    },
                    (true, "advisories" | "licenses", "version") if matches!(value.value, Value::Integer(2)) => {
                        Some(())
                    }
                    (true, "bans", "workspace-default-features" | "external-default-features")
                        if field(&key.name) == Some("allow") =>
                    {
                        Some(())
                    }
                    (true, "output", "feature-depth") if matches!(value.value, Value::Integer(0..)) => Some(()),
                    (true, "bans", "allow") if strings(&doc, value).is_some_and(|v| v.is_empty()) => Some(()),
                    (true, "bans", "skip" | "skip-tree") => {
                        let Value::Array(arr) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        for (index, n) in doc.items(arr).enumerate() {
                            let at = format!("{path}[{index}]");
                            let Some((name, version)) = spec(&doc, n) else {
                                unconverted_keys(&doc, n, file, &at, &mut report);
                                continue;
                            };
                            let mut row = format!("{{ package = {}", quote(name));
                            if let Some(v) = version {
                                write!(row, ", version = {}", quote(&v)).unwrap_or_default();
                            }
                            if let Value::Table(t) = &n.value {
                                more(
                                    &doc,
                                    t,
                                    &["name", "crate", "version", "reason", "depth"],
                                    file,
                                    &at,
                                    &mut report,
                                );
                            }
                            if key.name == "skip-tree" {
                                let depth = match &n.value {
                                    Value::Table(t) => doc.get(t, "depth"),
                                    _ => None,
                                };
                                let depth = match depth.map(|n| &n.value) {
                                    None => Some(u32::MAX),
                                    Some(Value::Integer(n)) => u32::try_from(*n).ok(),
                                    _ => None,
                                };
                                let Some(depth) = depth else {
                                    report.push(unconverted(file, &at));
                                    continue;
                                };
                                write!(row, ", depth = {depth}").unwrap_or_default();
                            }
                            row.push_str(" }");
                            skipped.push(row);
                        }
                        Some(())
                    }
                    (true, "bans", "build") => {
                        let Value::Table(t) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        more(
                            &doc,
                            t,
                            &["allow-build-scripts", "include-workspace"],
                            file,
                            &path,
                            &mut report,
                        );
                        let workspace = match doc.get(t, "include-workspace").map(|n| &n.value) {
                            Some(Value::Boolean(b)) => *b,
                            None => false,
                            _ => {
                                report.push(unconverted(file, &format!("{path}.include-workspace")));
                                false
                            }
                        };
                        writeln!(text, "build-scripts-workspace = {workspace}").unwrap_or_default();
                        doc.get(t, "allow-build-scripts")
                            .and_then(|list| strings(&doc, list))
                            .map(|list| item(&mut text, "build-scripts", &list))
                    }
                    (true, "licenses", "private") => {
                        let Value::Table(t) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        more(&doc, t, &["ignore", "registries"], file, &path, &mut report);
                        match doc.get(t, "ignore").map(|n| &n.value) {
                            Some(Value::Boolean(true)) => doc
                                .get(t, "registries")
                                .map_or(Some(Vec::new()), |n| strings(&doc, n))
                                .map(|v| item(&mut text, "private-licenses", &v)),
                            None | Some(Value::Boolean(false)) => Some(()),
                            _ => None,
                        }
                    }
                    (true, "licenses", "allow") => strings(&doc, value).map(|list| item(&mut text, "licenses", &list)),
                    (true, "sources", "allow-registry" | "allow-git") => strings(&doc, value).map(|list| {
                        let git = key.name == "allow-git";
                        let converted = sources(list, git, file, &path, &mut report);
                        item(&mut text, if git { "git" } else { "registries" }, &converted);
                    }),
                    (true, "advisories", "yanked" | "unused-ignored-advisory")
                    | (true, "licenses", "unused-license-exception" | "unused-allowed-license")
                    | (true, "bans", "multiple-versions" | "wildcards") => {
                        let native = match key.name.as_ref() {
                            "unused-ignored-advisory" => "unused-advisories",
                            "unused-license-exception" => "unused-licenses",
                            "unused-allowed-license" => "unused-allowed-licenses",
                            "multiple-versions" => "duplicates",
                            other => other,
                        };
                        field(&key.name)
                            .filter(|s| matches!(*s, "allow" | "warn" | "deny"))
                            .map(|level| {
                                writeln!(text, "{native} = {}", quote(level)).unwrap_or_default();
                            })
                    }
                    (true, "sources", "unknown-registry" | "unknown-git") => field(&key.name)
                        .filter(|v| matches!(*v, "deny" | "warn" | "allow"))
                        .map(|level| {
                            let native = if key.name == "unknown-registry" {
                                "unknown-registries"
                            } else {
                                "unknown-git"
                            };
                            writeln!(text, "{native} = {}", quote(level)).unwrap_or_default();
                        }),
                    (true, "sources", "allow-org") => {
                        let Value::Table(t) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        let mut orgs = Vec::new();
                        for (k, v) in doc.entries(t) {
                            let host = match k.name.as_ref() {
                                "github" => "github.com",
                                "gitlab" => "gitlab.com",
                                "bitbucket" => "bitbucket.org",
                                _ => {
                                    report.push(unconverted(file, &format!("{path}.{}", k.name)));
                                    continue;
                                }
                            };
                            if let Some(names) = strings(&doc, v) {
                                orgs.extend(names.into_iter().map(|name| format!("{host}/{name}")));
                            } else {
                                report.push(unconverted(file, &format!("{path}.{}", k.name)));
                            }
                        }
                        item(
                            &mut text,
                            "git-organizations",
                            &orgs.iter().map(String::as_str).collect::<Vec<_>>(),
                        );
                        Some(())
                    }
                    (true, "sources", "unused-allowed-org") if field(&key.name) == Some("allow") => Some(()),
                    (true, "advisories", "unmaintained" | "unsound") => field(&key.name)
                        .filter(|v| matches!(*v, "all" | "none" | "workspace" | "transitive"))
                        .map(|v| {
                            writeln!(text, "{} = {}", key.name, quote(v)).unwrap_or_default();
                        }),
                    (true, "licenses", "clarify") => {
                        let Value::Array(a) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        let mut rules = Vec::new();
                        for (i, n) in doc.items(a).enumerate() {
                            let at = format!("{path}[{i}]");
                            let parsed = (|| {
                                let Value::Table(t) = &n.value else { return None };
                                let (package, None) = spec(&doc, n)? else { return None };
                                more(
                                    &doc,
                                    t,
                                    &["name", "version", "crate", "expression", "license-files"],
                                    file,
                                    &at,
                                    &mut report,
                                );
                                let expr = doc.string(t, "expression").ok()??;
                                let files = doc.array(t, "license-files").ok()??;
                                let mut files = doc.items(files);
                                let Value::Table(f) = &files.next()?.value else {
                                    return None;
                                };
                                if files.next().is_some() {
                                    return None;
                                }
                                more(
                                    &doc,
                                    f,
                                    &["path", "hash"],
                                    file,
                                    &format!("{at}.license-files[0]"),
                                    &mut report,
                                );
                                let path = doc.string(f, "path").ok()??;
                                let Value::Integer(hash) = doc.get(f, "hash")?.value else {
                                    return None;
                                };
                                Some(format!(
                                    "{{ package = {}, file = {}, xxh32 = {}, expression = {} }}",
                                    quote(package),
                                    quote(path),
                                    u32::try_from(hash).ok()?,
                                    quote(expr)
                                ))
                            })();
                            if let Some(row) = parsed {
                                rules.push(row);
                            } else {
                                unconverted_keys(&doc, n, file, &at, &mut report);
                            }
                        }
                        writeln!(text, "clarify = [{}]", rules.join(", ")).unwrap_or_default();
                        Some(())
                    }
                    (true, "bans", "highlight") if field(&key.name) == Some("all") => Some(()),
                    (true, "bans", "allow-wildcard-paths") => match value.value {
                        Value::Boolean(b) => {
                            writeln!(text, "wildcard-paths = {b}").unwrap_or_default();
                            Some(())
                        }
                        _ => None,
                    },
                    (true, "bans", "std-replacements") => {
                        if let Value::Table(t) = &value.value
                            && doc.string(t, "scope").ok().flatten() == Some("workspace")
                            && let Ok(Some(level @ ("allow" | "warn" | "deny"))) = doc.string(t, "level")
                        {
                            more(&doc, t, &["scope", "level"], file, &path, &mut report);
                            writeln!(text, "std-replacements = {}", quote(level)).unwrap_or_default();
                            Some(())
                        } else {
                            None
                        }
                    }
                    (true, "licenses", "confidence-threshold") => match value.value {
                        Value::Float(n) if (0.0..=1.0).contains(&n) => {
                            writeln!(text, "license-confidence = {n:?}").unwrap_or_default();
                            Some(())
                        }
                        _ => None,
                    },
                    (true, "licenses", "exceptions") | (true, "bans", "deny" | "features") => {
                        let Value::Array(list) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        let mut rows = Vec::new();
                        for (i, entry) in doc.items(list).enumerate() {
                            let at = format!("{path}[{i}]");
                            let converted = match key.name.as_ref() {
                                "exceptions" => license_exceptions(&doc, entry, file, &at, &mut report)
                                    .map(|imported| exceptions.extend(imported)),
                                "deny" => denied_package(&doc, entry, file, &at, &mut report).map(|row| rows.push(row)),
                                _ => feature_rule(&doc, entry, file, &at, &mut report).map(|row| rows.push(row)),
                            };
                            if converted.is_none() {
                                unconverted_keys(&doc, entry, file, &at, &mut report);
                            }
                        }
                        if key.name != "exceptions" {
                            writeln!(text, "{} = [{}]", key.name, rows.join(", ")).unwrap_or_default();
                        }
                        Some(())
                    }
                    (_, "advisories", "ignore") => {
                        if let Some(ids) = strings(&doc, value) {
                            for id in ids {
                                exceptions.push(exception(file, "*", id, None));
                            }
                            report.push(review(file, &path));
                            Some(())
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if converted.is_none() {
                    unconverted_keys(&doc, value, file, &path, &mut report);
                }
            }
        }
    }
    if !skipped.is_empty() {
        writeln!(text, "skip-duplicates = [{}]", skipped.join(", ")).unwrap_or_default();
    }
    if !exceptions.is_empty() {
        writeln!(text, "exceptions = [{}]", exceptions.join(", ")).unwrap_or_default();
    }
    (text, report)
}

/// The native sources of the `allow-registry` or `allow-git` list `list`. Each spelling of crates.io becomes
/// `crates-io`. A local git URL stays out, and the report names it.
fn sources<'a>(list: Vec<&'a str>, git: bool, file: &str, path: &str, report: &mut Vec<Line>) -> Vec<&'a str> {
    let mut converted = Vec::with_capacity(list.len());
    for (i, source) in list.into_iter().enumerate() {
        let url = source.strip_prefix("git+").unwrap_or(source);
        // cargo-deny requires a URL host. A local file allowance would grant a new source.
        if git && url.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:")) {
            report.push(unconverted(file, &format!("{path}[{i}]")));
        } else if !git
            && matches!(
                source.trim_end_matches('/'),
                "https://github.com/rust-lang/crates.io-index"
                    | "https://index.crates.io"
                    | "sparse+https://index.crates.io"
            )
        {
            converted.push("crates-io");
        } else {
            converted.push(url);
        }
    }
    converted
}

/// The native exceptions of the entry `entry` of `licenses.exceptions`: one for each license that it allows.
/// `None` for an entry that does not convert.
fn license_exceptions(
    doc: &Document<'_>,
    entry: &Node<'_>,
    file: &str,
    at: &str,
    report: &mut Vec<Line>,
) -> Option<Vec<String>> {
    let Value::Table(table) = &entry.value else { return None };
    let (name, version) = spec(doc, entry)?;
    more(
        doc,
        table,
        &["name", "version", "crate", "allow", "reason"],
        file,
        at,
        report,
    );
    let allow = strings(doc, doc.get(table, "allow")?)?;
    if version.is_some() {
        return None;
    }
    report.push(review(file, at));
    let reason = doc.string(table, "reason").ok().flatten();
    let rule = |id| exception(file, name, &format!("license:{id}"), reason);
    Some(allow.into_iter().map(rule).collect())
}

/// The native row of the entry `entry` of `bans.deny`: a package spec, or a table with its reason and its wrappers.
/// `None` for an entry that does not convert.
fn denied_package(
    doc: &Document<'_>,
    entry: &Node<'_>,
    file: &str,
    at: &str,
    report: &mut Vec<Line>,
) -> Option<String> {
    let (name, version) = spec(doc, entry)?;
    let table = match &entry.value {
        Value::Table(table) => Some(table),
        _ => None,
    };
    let mut reason = "denied by project policy";
    let mut wrappers = None;
    let mut duplicates = false;
    if let Some(table) = table {
        more(
            doc,
            table,
            &[
                "name",
                "version",
                "crate",
                "reason",
                "wrappers",
                "deny-multiple-versions",
            ],
            file,
            at,
            report,
        );
        reason = doc.string(table, "reason").ok()?.unwrap_or(reason);
        wrappers = doc.get(table, "wrappers");
        duplicates = match doc.get(table, "deny-multiple-versions").map(|v| &v.value) {
            None => false,
            Some(Value::Boolean(b)) => *b,
            _ => return None,
        };
        if duplicates && wrappers.is_some() {
            return None;
        }
    }
    let mut row = format!("{{ package = {}, reason = {}", quote(name), quote(reason));
    if let Some(version) = version {
        write!(row, ", version = {}", quote(&version)).unwrap_or_default();
    }
    if duplicates {
        row.push_str(", duplicates = true");
    }
    if let Some(wrappers) = wrappers {
        write!(row, ", via = {}", toml::string_array(strings(doc, wrappers)?)).unwrap_or_default();
    }
    row.push_str(" }");
    Some(row)
}

/// The native row of the entry `entry` of `bans.features`: its package, its feature lists, and `exact`. `None` for an
/// entry that does not convert.
fn feature_rule(doc: &Document<'_>, entry: &Node<'_>, file: &str, at: &str, report: &mut Vec<Line>) -> Option<String> {
    let Value::Table(table) = &entry.value else { return None };
    let (name, version) = spec(doc, entry)?;
    more(
        doc,
        table,
        &["name", "version", "crate", "allow", "deny", "exact"],
        file,
        at,
        report,
    );
    if version.is_some() {
        return None;
    }
    let mut row = format!("{{ package = {}", quote(name));
    for key in ["allow", "deny"] {
        if let Some(features) = doc.get(table, key) {
            write!(row, ", {key} = {}", toml::string_array(strings(doc, features)?)).unwrap_or_default();
        }
    }
    if let Some(exact) = doc.get(table, "exact") {
        let Value::Boolean(exact) = exact.value else {
            return None;
        };
        write!(row, ", exact = {exact}").unwrap_or_default();
    }
    row.push_str(" }");
    Some(row)
}

fn strings<'a>(doc: &'a Document<'_>, node: &'a Node<'_>) -> Option<Vec<&'a str>> {
    let Value::Array(arr) = &node.value else { return None };
    doc.items(arr)
        .map(|v| match &v.value {
            Value::String(s) => Some(s.as_ref()),
            _ => None,
        })
        .collect()
}

fn item(out: &mut String, key: &str, list: &[&str]) {
    writeln!(out, "{key} = {}", toml::string_array(list)).unwrap_or_default();
}

/// Reads both cargo-deny package specifications and the older name and version fields.
fn spec<'a>(doc: &'a Document<'_>, entry: &'a Node<'_>) -> Option<(&'a str, Option<String>)> {
    match &entry.value {
        Value::String(s) => package_spec(s),
        Value::Table(t) => match (
            doc.string(t, "crate").ok()?,
            doc.string(t, "name").ok()?,
            doc.string(t, "version").ok()?,
        ) {
            (Some(s), None, None) => package_spec(s),
            (None, Some(name), ver)
                if crate::project::read::is_name(name)
                    && ver.is_none_or(|v| crate::format::semver::VersionReq::parse(v).is_ok()) =>
            {
                Some((name, ver.map(str::to_owned)))
            }
            _ => None,
        },
        _ => None,
    }
}
/// cargo-deny uses `@` for an exact requirement and `:` for a semver range.
fn package_spec(text: &str) -> Option<(&str, Option<String>)> {
    let (name, version) = if let Some((name, version)) = text.split_once('@') {
        if !version.starts_with(|c: char| c.is_ascii_digit()) || version.contains(',') {
            return None;
        }
        (name, Some(format!("={version}")))
    } else if let Some((name, version)) = text.split_once(':') {
        (name, Some(version.to_owned()))
    } else {
        (text, None)
    };
    (crate::project::read::is_name(name)
        && version
            .as_ref()
            .is_none_or(|v| crate::format::semver::VersionReq::parse(v).is_ok()))
    .then_some((name, version))
}

fn more(doc: &Document<'_>, table: &Table<'_>, known: &[&str], file: &str, path: &str, report: &mut Vec<Line>) {
    for (key, value) in doc
        .entries(table)
        .filter(|(key, _)| !known.contains(&key.name.as_ref()))
    {
        unconverted_keys(doc, value, file, &format!("{path}.{}", key.name), report);
    }
}

/// The TOML reader bounds nesting. Name each unsupported leaf in an array or nested table.
fn unconverted_keys(doc: &Document<'_>, node: &Node<'_>, file: &str, path: &str, report: &mut Vec<Line>) {
    match &node.value {
        Value::Table(table) if doc.entries(table).next().is_some() => more(doc, table, &[], file, path, report),
        Value::Array(array) if doc.items(array).any(|item| matches!(item.value, Value::Table(_))) => {
            for (index, item) in doc.items(array).enumerate() {
                unconverted_keys(doc, item, file, &format!("{path}[{index}]"), report);
            }
        }
        _ => report.push(unconverted(file, path)),
    }
}

fn unconverted(file: &str, path: &str) -> Line {
    line(
        "SR3003",
        file,
        path.to_owned(),
        "review this policy key before enabling the native supply-chain check",
    )
}

fn review(file: &str, path: &str) -> Line {
    line(
        "SR3003",
        file,
        path.to_owned(),
        "review each imported exception and set its reason and expiry in the native policy",
    )
}

fn exception(file: &str, package: &str, rule: &str, reason: Option<&str>) -> String {
    let reason = reason.map_or_else(|| format!("imported from {file}. Review before use"), str::to_owned);
    format!(
        "{{ package = {}, rule = {}, reason = {}, expires = 1970-01-01 }}",
        quote(package),
        quote(rule),
        quote(&reason)
    )
}
