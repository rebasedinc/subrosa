//! Migrates supply-chain policy from cargo-deny and cargo-audit into the native root policy.

use super::{Line, line};
use crate::format::toml::{self, Document, Node, Table, Value, quote};
use std::fmt::Write as _;

pub(super) const FILES: [&str; 2] = ["deny.toml", ".cargo/audit.toml"];

/// The converted policy and each source key that still needs a decision.
pub(super) fn convert(inputs: [Option<&[u8]>; 2]) -> (String, Vec<Line>) {
    let mut text = String::from("\n[policy.supply-chain]\n");
    let mut report = Vec::new();
    let mut exceptions = Vec::new();
    for (file, bytes) in FILES.into_iter().zip(inputs) {
        let Some(bytes) = bytes else { continue };
        let Ok(doc) = toml::parse(bytes) else {
            report.push(line(
                "SR3003",
                file,
                "the policy file".into(),
                "correct the invalid TOML and import the policy again",
            ));
            continue;
        };
        for (section, node) in doc.entries(doc.root()) {
            let Value::Table(table) = &node.value else {
                report.push(unconverted(file, &section.name));
                continue;
            };
            for (key, value) in doc.entries(table) {
                let path = format!("{}.{}", section.name, key.name);
                let field = |key: &str| doc.string(table, key).ok().flatten();
                let converted = match (file, section.name.as_ref(), key.name.as_ref()) {
                    ("deny.toml", "graph", "targets") => {
                        strings(&doc, value).map(|list| item(&mut text, "targets", &list))
                    }
                    ("deny.toml", "licenses", "allow") => {
                        strings(&doc, value).map(|list| item(&mut text, "licenses", &list))
                    }
                    ("deny.toml", "sources", "allow-registry" | "allow-git") => strings(&doc, value).map(|list| {
                        let git = key.name == "allow-git";
                        let converted = sources(list, git, file, &path, &mut report);
                        item(&mut text, if git { "git" } else { "registries" }, &converted);
                    }),
                    ("deny.toml", "advisories", "yanked" | "unused-ignored-advisory")
                    | ("deny.toml", "licenses", "unused-license-exception")
                    | ("deny.toml", "bans", "multiple-versions" | "wildcards") => {
                        let native = match key.name.as_ref() {
                            "unused-ignored-advisory" => "unused-advisories",
                            "unused-license-exception" => "unused-licenses",
                            "multiple-versions" => "duplicates",
                            other => other,
                        };
                        field(&key.name)
                            .filter(|s| matches!(*s, "allow" | "warn" | "deny"))
                            .map(|level| {
                                writeln!(text, "{native} = {}", quote(level)).unwrap_or_default();
                            })
                    }
                    ("deny.toml", "sources", "unknown-registry" | "unknown-git")
                        if field(&key.name) == Some("deny") =>
                    {
                        Some(())
                    }
                    ("deny.toml", "advisories", "unmaintained" | "unsound") if field(&key.name) == Some("all") => {
                        Some(())
                    }
                    ("deny.toml", "bans", "highlight") if field(&key.name) == Some("all") => Some(()),
                    ("deny.toml", "bans", "allow-wildcard-paths") => match value.value {
                        Value::Boolean(b) => {
                            writeln!(text, "wildcard-paths = {b}").unwrap_or_default();
                            Some(())
                        }
                        _ => None,
                    },
                    ("deny.toml", "bans", "std-replacements") => {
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
                    ("deny.toml", "licenses", "confidence-threshold") => match value.value {
                        Value::Float(n) if (0.0..=1.0).contains(&n) => {
                            writeln!(text, "license-confidence = {n:?}").unwrap_or_default();
                            Some(())
                        }
                        _ => None,
                    },
                    ("deny.toml", "licenses", "exceptions") | ("deny.toml", "bans", "deny" | "features") => {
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
    let (name, version) = package_spec(doc.string(table, "crate").ok().flatten()?)?;
    more(doc, table, &["crate", "allow", "reason"], file, at, report);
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
    let (spec, table) = match &entry.value {
        Value::String(spec) => (spec.as_ref(), None),
        Value::Table(table) => (doc.string(table, "crate").ok().flatten()?, Some(table)),
        _ => return None,
    };
    let (name, version) = package_spec(spec)?;
    let mut reason = "denied by project policy";
    let mut wrappers = None;
    if let Some(table) = table {
        more(doc, table, &["crate", "reason", "wrappers"], file, at, report);
        reason = doc.string(table, "reason").ok()?.unwrap_or(reason);
        wrappers = doc.get(table, "wrappers");
    }
    let mut row = format!("{{ package = {}, reason = {}", quote(name), quote(reason));
    if let Some(version) = version {
        write!(row, ", version = {}", quote(&version)).unwrap_or_default();
    }
    if let Some(wrappers) = wrappers {
        write!(row, ", via = {}", array(&strings(doc, wrappers)?)).unwrap_or_default();
    }
    row.push_str(" }");
    Some(row)
}

/// The native row of the entry `entry` of `bans.features`: its package, its feature lists, and `exact`. `None` for an
/// entry that does not convert.
fn feature_rule(doc: &Document<'_>, entry: &Node<'_>, file: &str, at: &str, report: &mut Vec<Line>) -> Option<String> {
    let Value::Table(table) = &entry.value else { return None };
    let (name, version) = package_spec(doc.string(table, "crate").ok().flatten()?)?;
    more(doc, table, &["crate", "allow", "deny", "exact"], file, at, report);
    if version.is_some() {
        return None;
    }
    let mut row = format!("{{ package = {}", quote(name));
    for key in ["allow", "deny"] {
        if let Some(features) = doc.get(table, key) {
            write!(row, ", {key} = {}", array(&strings(doc, features)?)).unwrap_or_default();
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

fn array(list: &[&str]) -> String {
    format!("[{}]", list.iter().map(|s| quote(s)).collect::<Vec<_>>().join(", "))
}

fn item(out: &mut String, key: &str, list: &[&str]) {
    writeln!(out, "{key} = {}", array(list)).unwrap_or_default();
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
