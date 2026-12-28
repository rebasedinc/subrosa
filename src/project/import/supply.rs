//! Migrates supply-chain policy from cargo-deny and cargo-audit into the native root policy.

use super::{Line, line};
use crate::{
    diagnostic::Diagnostic,
    engine::{Failure, Reads},
    format::toml::{self, Document, Node, Table, Value, quote},
    project::{Root, Settings, supply::Exception},
};
use std::fmt::Write as _;

pub(super) const DENY: [&str; 4] = ["deny.toml", ".deny.toml", ".cargo/deny.toml", ".config/deny.toml"];
pub(super) const AUDIT: &str = ".cargo/audit.toml";

/// Return the converted policy, unsupported keys and exceptions that still need review.
pub(super) fn convert(
    inputs: [Option<(&str, &[u8])>; 2],
    exceptions: &mut Exceptions<'_>,
) -> (String, Vec<Line>, Vec<Line>) {
    let mut text = String::from("\n[policy.supply-chain]\nscope = \"full-lock\"\nregistry-advisories-only = true\n");
    if inputs[1].is_some() {
        text.push_str("audit-full-lock = true\n");
    }
    let mut report = Vec::new();
    let mut audit = crate::project::supply::Audit::default();
    let mut skipped = Vec::new();
    let mut advisory_sources = std::collections::BTreeSet::new();
    let mut allowed = Vec::new();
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
        let advisories = doc.table(doc.root(), "advisories").ok().flatten();
        let disabled = advisories
            .and_then(|t| doc.get(t, "disable-yank-checking"))
            .is_some_and(|n| matches!(n.value, Value::Boolean(true)));
        let default_expiry = advisories
            .and_then(|t| doc.string(t, "ignore-expiry").ok().flatten())
            .and_then(expiry_date);
        if file == AUDIT {
            if missing_quiet(&doc) {
                report.push(line(
                    "SR3003",
                    file,
                    "output.quiet".into(),
                    "Cargo Audit requires `quiet` in `[output]`. Set it to true or false",
                ));
            }
        } else {
            text.push_str("skip-forwarded-duplicates = true\n");
            let supplied = |section, key| {
                doc.table(doc.root(), section)
                    .ok()
                    .flatten()
                    .and_then(|t| doc.get(t, key))
                    .is_some()
            };
            for (section, key, native, fallback) in [
                (
                    "advisories",
                    "yanked",
                    "yanked",
                    if disabled { "allow" } else { "warn" },
                ),
                (
                    "advisories",
                    "patched",
                    "patched",
                    if disabled { "allow" } else { "warn" },
                ),
                ("advisories", "unused-ignored-advisory", "unused-advisories", "warn"),
                ("advisories", "unmaintained", "unmaintained", "workspace"),
                ("advisories", "unsound", "unsound", "workspace"),
                ("bans", "multiple-versions", "duplicates", "warn"),
                ("sources", "unused-allowed-source", "unused-allowed-source", "warn"),
                ("sources", "unused-allowed-org", "unused-allowed-org", "warn"),
                ("sources", "unknown-registry", "unknown-registries", "warn"),
                ("sources", "unknown-git", "unknown-git", "warn"),
                ("licenses", "unused-license-exception", "unused-licenses", "warn"),
                ("licenses", "unused-allowed-license", "unused-allowed-licenses", "warn"),
            ] {
                if !supplied(section, key) {
                    writeln!(text, "{native} = {}", quote(fallback)).unwrap_or_default();
                }
            }
            if !supplied("licenses", "include-dev") {
                text.push_str("license-exclude-dev = true\n");
            }
            if !supplied("bans", "multiple-versions-include-dev") {
                text.push_str("duplicates-exclude-dev = true\n");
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
                    // Preserve Cargo's checkout options in the original file. A project cannot select a native cache or transport.
                    (true, "advisories", "db-path") | (false, "database", "path") => field(&key.name)
                        .filter(|s| !s.is_empty() && !s.contains('\0'))
                        .map(|_| ()),
                    (true, "advisories", "git-fetch-with-cli") | (false, "database", "git-fetch-with-cli")
                        if matches!(value.value, Value::Boolean(_)) =>
                    {
                        Some(())
                    }
                    (true, "advisories", "db-urls") => {
                        strings(&doc, value).filter(|urls| !urls.is_empty()).map(|urls| {
                            for (index, url) in urls.into_iter().enumerate() {
                                report.extend(source_review(
                                    &mut advisory_sources,
                                    file,
                                    format!("{path}[{index}]"),
                                    url,
                                ));
                            }
                        })
                    }
                    (false, _, _) if audit_setting(&mut audit, &doc, &path, value) => Some(()),
                    (false, "database", "url") => field("url")
                        .map(|url| report.extend(source_review(&mut advisory_sources, file, path.clone(), url))),
                    (true, "graph", "exclude") => strings(&doc, value)
                        .filter(|specs| {
                            specs
                                .iter()
                                .all(|spec| crate::project::supply::exclusion(spec).is_some())
                        })
                        .map(|specs| item(&mut text, "graph-exclude", &specs)),
                    (true, "licenses", "include-dev" | "include-build")
                    | (true, "bans", "multiple-versions-include-dev") => match value.value {
                        Value::Boolean(enabled) => {
                            if !enabled {
                                let flag = match key.name.as_ref() {
                                    "include-dev" => "license-exclude-dev",
                                    "include-build" => "license-exclude-build",
                                    _ => "duplicates-exclude-dev",
                                };
                                writeln!(text, "{flag} = true").unwrap_or_default();
                            }
                            Some(())
                        }
                        _ => None,
                    },
                    (true, "graph", "targets") => (|| {
                        let Value::Array(arr) = &value.value else { return None };
                        let mut targets = Vec::new();
                        let mut features = Vec::new();
                        for target in doc.items(arr) {
                            let (triple, values) = match &target.value {
                                Value::String(t) => (t.as_ref(), Vec::new()),
                                Value::Table(t) => {
                                    let triple = doc.string(t, "triple").ok()??;
                                    if doc
                                        .entries(t)
                                        .any(|(key, _)| !matches!(key.name.as_ref(), "triple" | "features"))
                                    {
                                        return None;
                                    }
                                    let values = match doc.get(t, "features") {
                                        Some(list) => strings(&doc, list)?,
                                        None => Vec::new(),
                                    };
                                    (triple, values)
                                }
                                _ => return None,
                            };
                            if triple.is_empty() || targets.contains(&triple) {
                                return None;
                            }
                            features.push(format!("{} = {}", quote(triple), toml::string_array(values)));
                            targets.push(triple);
                        }
                        item(&mut text, "targets", &targets);
                        if !features.is_empty() {
                            writeln!(text, "target-features = {{ {} }}", features.join(", ")).unwrap_or_default();
                        }
                        Some(())
                    })(),
                    (true, "graph", "all-features" | "no-default-features" | "exclude-dev" | "exclude-unpublished") => {
                        match value.value {
                            Value::Boolean(b) => {
                                writeln!(text, "{} = {b}", key.name).unwrap_or_default();
                                Some(())
                            }
                            _ => None,
                        }
                    }
                    (true, "advisories" | "licenses", "version") if matches!(value.value, Value::Integer(2)) => {
                        Some(())
                    }
                    (true, "graph", "features") => strings(&doc, value).map(|v| item(&mut text, "graph-features", &v)),
                    (true, "sources", "required-git-spec") => field(&key.name)
                        .filter(|v| crate::project::supply::GIT_SPECS.contains(v))
                        .map(|v| writeln!(text, "required-git-spec = {}", quote(v)).unwrap_or_default()),
                    (true, "sources", "private") => strings(&doc, value).map(|list| {
                        let mut prefixes = Vec::new();
                        for (i, url) in list.into_iter().enumerate() {
                            if crate::project::supply::private_source(url).is_some() {
                                prefixes.push(url);
                            } else {
                                report.push(unconverted(file, &format!("{path}[{i}]")));
                            }
                        }
                        item(&mut text, "private-sources", &prefixes);
                    }),
                    (true, "output", "feature-depth") if matches!(value.value, Value::Integer(0..)) => Some(()),
                    (true, "bans", "allow-workspace") => match value.value {
                        Value::Boolean(b) => {
                            writeln!(text, "allow-workspace = {b}").unwrap_or_default();
                            Some(())
                        }
                        _ => None,
                    },
                    (true, "advisories", "maximum-db-staleness") => field(&key.name).and_then(|value| {
                        let (seconds, nanos) = crate::project::supply::duration(value)?;
                        let age = if nanos == 0 { seconds.to_string() } else { quote(value) };
                        writeln!(text, "max-snapshot-age = {age}").unwrap_or_default();
                        Some(())
                    }),
                    (true, "advisories", "disable-yank-checking") if matches!(value.value, Value::Boolean(_)) => {
                        Some(())
                    }
                    (true, "advisories", "ignore-expiry") if default_expiry.is_some() => Some(()),
                    (true, "bans", "workspace-dependencies") => {
                        let Value::Table(t) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        more(
                            &doc,
                            t,
                            &["duplicates", "unused", "include-path-dependencies"],
                            file,
                            &path,
                            &mut report,
                        );
                        for name in ["duplicates", "unused"] {
                            match doc.string(t, name) {
                                Ok(None) => writeln!(text, "workspace-{name} = \"deny\"").unwrap_or_default(),
                                Ok(Some(level @ ("allow" | "warn" | "deny"))) => {
                                    writeln!(text, "workspace-{name} = {}", quote(level)).unwrap_or_default()
                                }
                                _ => report.push(unconverted(file, &format!("{path}.{name}"))),
                            }
                        }
                        match doc.get(t, "include-path-dependencies").map(|n| &n.value) {
                            Some(Value::Boolean(false)) => text.push_str("workspace-skip-paths = true\n"),
                            None | Some(Value::Boolean(true)) => {}
                            _ => report.push(unconverted(file, &format!("{path}.include-path-dependencies"))),
                        }
                        Some(())
                    }
                    (true, "bans", "skip" | "skip-tree" | "allow") => {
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
                                    if key.name == "skip-tree" {
                                        &["name", "crate", "version", "reason", "depth"]
                                    } else {
                                        &["name", "crate", "version", "reason"]
                                    },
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
                            if key.name == "allow" {
                                allowed.push(row);
                            } else {
                                skipped.push(row);
                            }
                        }
                        Some(())
                    }
                    (true, "bans", "build") => {
                        let Value::Table(t) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        if let Err(key) = scan(&doc) {
                            report.push(unconverted(file, &format!("{path}.{key}")));
                        }
                        more(
                            &doc,
                            t,
                            &[
                                "allow-build-scripts",
                                "include-workspace",
                                "executables",
                                "interpreted",
                                "script-extensions",
                                "enable-builtin-globs",
                                "include-dependencies",
                                "include-archives",
                                "bypass",
                            ],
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
                        if let Some(node) = doc.get(t, "allow-build-scripts") {
                            let key = format!("{path}.allow-build-scripts");
                            let Value::Array(scripts) = &node.value else {
                                report.push(unconverted(file, &key));
                                continue;
                            };
                            let mut names = Vec::new();
                            for (i, script) in doc.items(scripts).enumerate() {
                                if let Some((package, None)) = spec(&doc, script) {
                                    if let Value::Table(t) = &script.value {
                                        more(&doc, t, &["name", "crate"], file, &format!("{key}[{i}]"), &mut report);
                                    }
                                    names.push(package);
                                } else {
                                    unconverted_keys(&doc, script, file, &format!("{key}[{i}]"), &mut report);
                                }
                            }
                            item(&mut text, "build-scripts", &names);
                        }
                        Some(())
                    }
                    (true, "licenses", "private") => {
                        let Value::Table(t) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        more(
                            &doc,
                            t,
                            &["ignore", "registries", "ignore-sources"],
                            file,
                            &path,
                            &mut report,
                        );
                        if let Some(entry) = doc.get(t, "ignore-sources") {
                            let key = format!("{path}.ignore-sources");
                            if let Some(list) = strings(&doc, entry) {
                                let converted = sources(list, false, file, &key, &mut report);
                                item(&mut text, "private-license-sources", &converted);
                            } else {
                                report.push(unconverted(file, &key));
                            }
                        }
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
                    (true, "advisories", "yanked" | "patched" | "unused-ignored-advisory")
                    | (true, "licenses", "unused-license-exception" | "unused-allowed-license")
                    | (
                        true,
                        "sources",
                        "unknown-registry" | "unknown-git" | "unused-allowed-org" | "unused-allowed-source",
                    )
                    | (
                        true,
                        "bans",
                        "multiple-versions" | "wildcards" | "workspace-default-features" | "external-default-features",
                    ) => {
                        let native = match key.name.as_ref() {
                            "unused-ignored-advisory" => "unused-advisories",
                            "unused-license-exception" => "unused-licenses",
                            "unused-allowed-license" => "unused-allowed-licenses",
                            "unknown-registry" => "unknown-registries",
                            "multiple-versions" => "duplicates",
                            other => other,
                        };
                        field(&key.name)
                            .filter(|s| matches!(*s, "allow" | "warn" | "deny"))
                            .map(|level| {
                                let level = if matches!(native, "patched" | "yanked") && disabled {
                                    "allow"
                                } else {
                                    level
                                };
                                writeln!(text, "{native} = {}", quote(level)).unwrap_or_default();
                            })
                    }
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
                                let (package, version) = spec(&doc, n)?;
                                let version = version
                                    .map(|v| format!(", version = {}", quote(&v)))
                                    .unwrap_or_default();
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
                                let mut rows = Vec::new();
                                for (index, file_node) in doc.items(files).enumerate() {
                                    let Value::Table(f) = &file_node.value else { return None };
                                    more(
                                        &doc,
                                        f,
                                        &["path", "hash"],
                                        file,
                                        &format!("{at}.license-files[{index}]"),
                                        &mut report,
                                    );
                                    let path = doc.string(f, "path").ok()??;
                                    let Value::Integer(hash) = doc.get(f, "hash")?.value else {
                                        return None;
                                    };
                                    rows.push(format!(
                                        "{{ package = {}{version}, file = {}, xxh32 = {}, expression = {} }}",
                                        quote(package),
                                        quote(path),
                                        u32::try_from(hash).ok()?,
                                        quote(expr)
                                    ));
                                }
                                (!rows.is_empty()).then_some(rows)
                            })();
                            if let Some(rows) = parsed {
                                rules.extend(rows);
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
                        let Value::Table(t) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        if doc.get(t, "level").is_none() {
                            text.push_str("std-replacements = \"deny\"\n");
                        }
                        for (field, entry) in doc.entries(t) {
                            let at = format!("{path}.{}", field.name);
                            let key = field.name.as_ref();
                            if key == "ignore"
                                && let Value::Array(items) = &entry.value
                            {
                                for (index, item) in doc.items(items).enumerate() {
                                    let at = format!("{at}[{index}]");
                                    let Some((name, version)) = spec(&doc, item) else {
                                        unconverted_keys(&doc, item, file, &at, &mut report);
                                        continue;
                                    };
                                    let reason = if let Value::Table(t) = &item.value {
                                        more(&doc, t, &["crate", "name", "version", "reason"], file, &at, &mut report);
                                        doc.string(t, "reason").ok().flatten()
                                    } else {
                                        None
                                    };
                                    exceptions.push(
                                        (file, &at),
                                        name,
                                        version.as_deref(),
                                        "std-replacements",
                                        reason,
                                        None,
                                    );
                                }
                                continue;
                            }
                            let native = match (key, doc.string(t, key).ok().flatten()) {
                                ("level", Some(v @ ("allow" | "warn" | "deny"))) => Some(("std-replacements", v)),
                                ("scope", Some(v @ ("all" | "none" | "workspace" | "transitive"))) => {
                                    Some(("std-scope", v))
                                }
                                ("ignore-rust-version", Some(v @ ("all" | "none" | "workspace" | "transitive"))) => {
                                    Some(("std-ignore-rust-version", v))
                                }
                                ("rust-version", Some(v)) if crate::project::read::rust_release(v).is_some() => {
                                    Some(("std-rust-version", v))
                                }
                                _ => None,
                            };
                            if let Some((name, v)) = native {
                                writeln!(text, "{name} = {}", quote(v)).unwrap_or_default();
                            } else {
                                unconverted_keys(&doc, entry, file, &at, &mut report);
                            }
                        }
                        Some(())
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
                                "exceptions" => license_exceptions(&doc, entry, file, &at, &mut report, exceptions),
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
                        let Value::Array(items) = &value.value else {
                            report.push(unconverted(file, &path));
                            continue;
                        };
                        for (index, item) in doc.items(items).enumerate() {
                            let at = format!("{path}[{index}]");
                            if ignored(&doc, item, (file, &at), default_expiry.as_deref(), exceptions).is_none() {
                                unconverted_keys(&doc, item, file, &at, &mut report);
                            }
                        }
                        Some(())
                    }
                    _ => None,
                };
                if converted.is_none() {
                    unconverted_keys(&doc, value, file, &path, &mut report);
                }
            }
        }
    }
    if !allowed.is_empty() {
        writeln!(text, "allow = [{}]", allowed.join(", ")).unwrap_or_default();
    }
    if !skipped.is_empty() {
        writeln!(text, "skip-duplicates = [{}]", skipped.join(", ")).unwrap_or_default();
    }
    if !exceptions.rows.is_empty() {
        writeln!(text, "exceptions = [{}]", exceptions.rows.join(", ")).unwrap_or_default();
    }
    if !advisory_sources.is_empty() {
        writeln!(text, "advisory-sources = {}", toml::string_array(advisory_sources)).unwrap_or_default();
    }
    // Never copy a rejected URL or an unknown setting into the native manifest.
    if inputs.iter().any(Option::is_some) && report.iter().all(|line| line.diagnostic.code == "SR3006") {
        let files = inputs
            .into_iter()
            .flatten()
            .filter_map(|(file, bytes)| {
                let body = std::str::from_utf8(bytes).ok()?;
                Some(format!("{} = {}", quote(file), quote(body)))
            })
            .collect::<Vec<_>>();
        writeln!(text, "cargo-policy = {{ {} }}", files.join(", ")).unwrap_or_default();
    } else {
        // An empty table keeps Cargo audit scope even when there is no policy file to preserve.
        text.push_str("cargo-policy = {}\n");
    }
    (text, report, std::mem::take(&mut exceptions.reviews))
}

/// Cargo Audit defaults the whole output section, but requires `quiet` in an explicit section.
pub(in crate::project) fn missing_quiet(doc: &Document<'_>) -> bool {
    matches!(doc.table(doc.root(), "output"), Ok(Some(t)) if doc.get(t, "quiet").is_none())
}

/// Use the same typed settings on import and on every read of the preserved Cargo policy.
pub(in crate::project) fn audit_setting(
    audit: &mut crate::project::supply::Audit,
    doc: &Document<'_>,
    path: &str,
    value: &Node<'_>,
) -> bool {
    let dest = match (path, &value.value) {
        ("yanked.enabled", Value::Boolean(enabled)) => {
            audit.skip_yanks = !enabled;
            return true;
        }
        ("output.format", Value::String(s)) => return matches!(s.as_ref(), "terminal" | "json" | "sarif"),
        ("output.quiet", Value::Boolean(_)) => return true,
        ("output.deny", _) => &mut audit.denied,
        ("target.os", _) => &mut audit.os,
        ("target.arch", _) => &mut audit.arch,
        _ => return false,
    };
    let values = match &value.value {
        Value::String(s) if path != "output.deny" => vec![s.as_ref()],
        _ => match strings(doc, value) {
            Some(values) => values,
            None => return false,
        },
    };
    for name in values {
        if path == "output.deny" {
            if !matches!(name, "warnings" | "unmaintained" | "unsound" | "yanked") {
                return false;
            }
        } else if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return false;
        }
        dest.push(name.to_owned());
    }
    true
}

/// Read the same build rules on import and when loading the preserved Cargo policy.
pub(in crate::project) fn scan(doc: &Document<'_>) -> Result<Option<Box<crate::project::supply::Scan>>, String> {
    use crate::project::supply::{Bypass, Scan};
    let Some(bans) = doc.table(doc.root(), "bans").map_err(|_| "bans")? else {
        return Ok(None);
    };
    let Some(t) = doc.table(bans, "build").map_err(|_| "build")? else {
        return Ok(None);
    };
    let level = |key, default| match doc.string(t, key) {
        Ok(None) => Ok(default),
        Ok(Some(v @ ("deny" | "warn" | "allow"))) => Ok(v),
        _ => Err(key.to_owned()),
    };
    let flag = |key: &str| match doc.get(t, key).map(|v| &v.value) {
        None => Ok(false),
        Some(Value::Boolean(b)) => Ok(*b),
        _ => Err(key.to_owned()),
    };
    let list = |table: &Table<'_>, key: &str| {
        let Some(node) = doc.get(table, key) else {
            return Ok(Vec::new());
        };
        strings(doc, node)
            .map(|v| v.into_iter().map(str::to_owned).collect::<Vec<_>>())
            .ok_or_else(|| key.to_owned())
    };
    let checksum = |table: &Table<'_>, key: &str| {
        doc.string(table, key)
            .map_err(|_| key.to_owned())?
            .map(|s| crate::format::log::sha256(&s.to_ascii_lowercase()).ok_or_else(|| key.to_owned()))
            .transpose()
    };
    let mut extensions = list(t, "script-extensions")?;
    if extensions
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err("script-extensions".into());
    }
    if flag("enable-builtin-globs")? {
        extensions.extend(
            "bat cmd go java js _js es es6 pl perl pm 6pl 6pm p6 p6l p6m pl6 pm6 t ps1 psd1 psm1 py rb sh bash zsh"
                .split_ascii_whitespace()
                .map(str::to_owned),
        );
    }
    extensions.sort_unstable();
    extensions.dedup();
    let mut scan = Scan {
        dependencies: flag("include-dependencies")?,
        archives: flag("include-archives")?,
        interpreted: level("interpreted", "allow")?.to_owned(),
        extensions,
        bypass: Vec::new(),
    };
    if let Some(items) = doc.array(t, "bypass").map_err(|_| "bypass")? {
        for (i, item) in doc.items(items).enumerate() {
            let at = format!("bypass[{i}]");
            let Value::Table(row) = &item.value else { return Err(at) };
            let Some((name, version)) = spec(doc, item) else {
                return Err(at);
            };
            for (k, _) in doc.entries(row) {
                if !matches!(
                    k.name.as_ref(),
                    "crate" | "name" | "version" | "allow" | "allow-globs" | "required-features" | "build-script"
                ) {
                    return Err(format!("{at}.{}", k.name));
                }
            }
            let mut rule = Bypass {
                package: name.to_owned(),
                version: version
                    .map(|v| crate::format::semver::VersionReq::parse(&v))
                    .transpose()
                    .map_err(|_| at.clone())?,
                script: checksum(row, "build-script").map_err(|key| format!("{at}.{key}"))?,
                features: list(row, "required-features").map_err(|key| format!("{at}.{key}"))?,
                globs: list(row, "allow-globs").map_err(|key| format!("{at}.{key}"))?,
                paths: Vec::new(),
            };
            for (n, glob) in rule.globs.iter().enumerate() {
                if glob.is_empty() || glob.contains(['?', '[', ']', '{', '}', '\\']) {
                    return Err(format!("{at}.allow-globs[{n}]"));
                }
            }
            if let Some(paths) = doc.array(row, "allow").map_err(|_| format!("{at}.allow"))? {
                for (n, path) in doc.items(paths).enumerate() {
                    let key = format!("{at}.allow[{n}]");
                    let Value::Table(p) = &path.value else { return Err(key) };
                    if let Some((k, _)) = doc
                        .entries(p)
                        .find(|(k, _)| !matches!(k.name.as_ref(), "path" | "checksum"))
                    {
                        return Err(format!("{key}.{}", k.name));
                    }
                    let path = doc
                        .string(p, "path")
                        .ok()
                        .flatten()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("{key}.path"))?;
                    if rule.paths.iter().any(|(prev, _)| prev == path) {
                        return Err(format!("{key}.path"));
                    }
                    rule.paths.push((
                        path.to_owned(),
                        checksum(p, "checksum").map_err(|k| format!("{key}.{k}"))?,
                    ));
                }
            }
            scan.bypass.push(rule);
        }
    }
    Ok((level("executables", "deny")? != "allow").then(|| Box::new(scan)))
}

/// Original paths and policy text in cargo-deny and cargo-audit order.
type CargoFiles<'a> = [Option<(&'a str, &'a str)>; 2];

/// Keep the original text out of the cached build settings and lock identity.
pub(in crate::project) fn originals<'d, 'a>(
    doc: &'d Document<'a>,
    table: &Table<'a>,
) -> Result<CargoFiles<'d>, String> {
    let mut files = [None, None];
    let Some(files_table) = doc
        .table(table, "cargo-policy")
        .map_err(|_| "`cargo-policy` needs a table")?
    else {
        return Ok(files);
    };
    for (key, node) in doc.entries(files_table) {
        let path = key.name.as_ref();
        let slot = if path == AUDIT {
            &mut files[1]
        } else if DENY.contains(&path) {
            &mut files[0]
        } else {
            return Err(format!("unknown Cargo policy path `{path}`"));
        };
        let Value::String(body) = &node.value else {
            return Err(format!("Cargo policy `{path}` needs TOML text"));
        };
        if slot.replace((path, body.as_ref())).is_some() {
            return Err("select only one cargo-deny policy file".into());
        }
    }
    Ok(files)
}

fn section<'d, 'a>(doc: &'d Document<'a>) -> Option<&'d Table<'a>> {
    let policy = doc.table(doc.root(), "policy").ok()??;
    doc.table(policy, "supply-chain").ok()?
}

pub(super) fn refuse(lines: Vec<Line>) -> Failure {
    lines
        .into_iter()
        .map(|line| {
            let mut error = line.diagnostic;
            error.severity = crate::diagnostic::Severity::Error;
            error
        })
        .collect()
}

/// Keep the original audit history in place. Each read joins the engine ledger for the current check.
pub(crate) async fn vet(
    reads: &mut impl Reads,
    root: &std::path::Path,
) -> Result<Result<crate::format::vet::Audits, String>, Failure> {
    use crate::format::vet::{Audits, FILES};
    let mut inputs = [None, None, None];
    for (slot, path) in inputs.iter_mut().zip(FILES) {
        *slot = reads.read(&root.join(path)).await?;
        if slot.is_none() {
            return Ok(Err(format!("missing Cargo Vet input `{path}`")));
        }
    }
    Ok(Audits::parse(
        inputs
            .each_ref()
            .map(|file| file.as_deref().map_or(&[][..], |b| &b[..])),
    ))
}

fn refused(why: String) -> Vec<Diagnostic> {
    vec![
        Diagnostic::error("SR3014", why)
            .help("reconcile the Cargo policy files and `[policy.supply-chain]` before export"),
    ]
}

fn policy_document(bytes: Option<&[u8]>) -> Result<Document<'_>, Vec<Diagnostic>> {
    let bytes = bytes.ok_or_else(|| refused("missing native policy".into()))?;
    toml::parse(bytes).map_err(|_| refused("cannot read the native policy".into()))
}

fn cargo_files<'d>(doc: &'d Document<'_>) -> Result<CargoFiles<'d>, Vec<Diagnostic>> {
    let table = section(doc).ok_or_else(|| refused("missing supply-chain policy".into()))?;
    originals(doc, table).map_err(refused)
}

/// An imported policy keeps Cargo's version selection and audit scope until the team requires the check.
/// Read the original table on demand. Its text stays out of the lock.
pub(crate) async fn native_policy(reads: &mut impl Reads, root: &Root, settings: &Settings) -> Result<bool, Failure> {
    if settings.required.contains(&"supply-chain") {
        return Ok(true);
    }
    let bytes = reads.read(&root.native().join(crate::MANIFEST)).await?;
    let doc = policy_document(bytes.as_deref().map(|b| &b[..]))?;
    Ok(section(&doc).is_none_or(|table| doc.get(table, "cargo-policy").is_none()))
}

pub(crate) fn has_cargo_policy(bytes: Option<&[u8]>) -> Result<bool, Vec<Diagnostic>> {
    Ok(cargo_files(&policy_document(bytes)?)? != [None, None])
}

/// Import can report a pending review. Only a checked export requires every original file on disk.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PolicyAction {
    Import,
    Write,
    Check,
}

/// Compare the rules after translating the original files again. Independent edits must never overwrite each other.
pub(crate) async fn export_policy(
    reads: &mut impl Reads,
    root: &Root,
    settings: &Settings,
    action: PolicyAction,
) -> Result<Vec<(String, String)>, Failure> {
    let Some(native) = settings.supply.as_deref() else {
        return Ok(Vec::new());
    };
    if native.cargo_vet {
        vet(reads, &root.dir).await?.map_err(refused)?;
    }
    let bytes = reads.read(&root.native().join(crate::MANIFEST)).await?;
    let doc = policy_document(bytes.as_deref().map(|b| &b[..]))?;
    let original = cargo_files(&doc)?;
    if original == [None, None] {
        return Ok(Vec::new());
    }
    let mut exceptions = Exceptions {
        reviewed: &native.exceptions,
        ..Exceptions::default()
    };
    let (text, mut lines, reviews) = convert(
        original.map(|f| f.map(|(path, text)| (path, text.as_bytes()))),
        &mut exceptions,
    );
    lines.retain(|line| line.diagnostic.code != "SR3006");
    if action != PolicyAction::Import {
        lines.extend(reviews);
    }
    if !lines.is_empty() {
        return Err(refuse(lines));
    }
    let translated = toml::parse(text.as_bytes()).map_err(|_| refused("cannot translate the Cargo policy".into()))?;
    let table = section(&translated).ok_or_else(|| refused("missing translated policy".into()))?;
    let mut expected = crate::project::supply::read(&translated, table).map_err(refused)?;
    // Keep the typed deadline. An advisory duration depends on the verified publication day.
    for (index, review) in exceptions.deadlines {
        let Some(row) = expected.exceptions.get_mut(index) else {
            return Err(refused("missing translated exception".into()));
        };
        row.expires = review.expires;
        row.relative = review.relative;
    }
    // An independent Subrosa archive pin and its expiry have no Cargo equivalent.
    expected.snapshot.clone_from(&native.snapshot);
    expected.snapshot_expires = native.snapshot_expires;
    expected.cargo_vet = native.cargo_vet;
    expected.require_reviews.clone_from(&native.require_reviews);
    if &expected != native {
        return Err(refused(
            "the imported Cargo policy and the native supply-chain rules differ".into(),
        ));
    }
    let mut files = Vec::new();
    // cargo-deny stops at the first matching file. Lower-priority files have no effect.
    for path in DENY.into_iter().chain([AUDIT]) {
        if path != AUDIT && !files.is_empty() {
            continue;
        }
        let held = reads.read(&root.dir.join(path)).await?;
        let Some((_, text)) = original.into_iter().flatten().find(|(file, _)| *file == path) else {
            if held.is_some() {
                return Err(refused(format!("unexpected Cargo policy file `{path}`")));
            }
            continue;
        };
        if let Some(bytes) = held {
            if crate::view::cargo::export::digest(&bytes) != crate::view::cargo::export::digest(text.as_bytes()) {
                return Err(refused(format!("Cargo policy file `{path}` changed after import")));
            }
        } else if action == PolicyAction::Check {
            return Err(refused(format!("missing Cargo policy file `{path}`. Run `sr export`")));
        }
        files.push((path.to_owned(), text.to_owned()));
    }
    Ok(files)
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

/// Each license has its own exception and review.
fn license_exceptions(
    doc: &Document<'_>,
    entry: &Node<'_>,
    file: &str,
    at: &str,
    report: &mut Vec<Line>,
    exceptions: &mut Exceptions<'_>,
) -> Option<()> {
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
    let reason = doc.string(table, "reason").ok()?;
    for id in allow {
        exceptions.push(
            (file, at),
            name,
            version.as_deref(),
            &format!("license:{id}"),
            reason,
            None,
        );
    }
    Some(())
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
                "use-instead",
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
    let suggestion;
    if let Some(table) = table
        && let Some(alternative) = doc.string(table, "use-instead").ok()?
    {
        suggestion = format!("{reason}. Use `{alternative}` instead");
        reason = &suggestion;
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
    let mut row = format!("{{ package = {}", quote(name));
    if let Some(version) = version {
        write!(row, ", version = {}", quote(&version)).unwrap_or_default();
    }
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

/// Never repeat a credential or follow a checkout URL during import. The database of RustSec needs no review, because
/// each audit reads it.
fn source_review(
    sources: &mut std::collections::BTreeSet<String>,
    file: &str,
    path: String,
    url: &str,
) -> Option<Line> {
    let origin = crate::vcs::Origin::parse(url, crate::vcs::Author::User);
    if origin.is_ok_and(|origin| origin.canonical() == "https://github.com/rustsec/advisory-db") {
        return None;
    }
    if !crate::format::log::AdvisorySet::source(url) {
        return Some(line(
            "SR3003",
            file,
            path,
            "supply an HTTPS source without credentials, a query or a fragment. Keep the external check",
        ));
    }
    sources.insert(url.to_owned());
    Some(line(
        "SR3006",
        file,
        path,
        &format!(
            "sign the source `{url}` in a trusted job, and set `advisory-trust` and `advisory-dir` on each machine. \
             See https://subrosa.sh/docs/private-advisories"
        ),
    ))
}

fn unconverted(file: &str, path: &str) -> Line {
    line(
        "SR3003",
        file,
        path.to_owned(),
        "review this policy key before enabling the native supply-chain check",
    )
}

/// cargo-deny includes the last day of an ignore. Native exceptions end at the start of the following day.
fn expiry_date(text: &str) -> Option<String> {
    if crate::project::supply::duration(text).is_some() {
        return Some(quote(text));
    }
    let mut date = toml::Datetime::parse(text)?;
    if date.time.is_some() {
        return None;
    }
    let next = toml::Date::from_unix_days(date.date?.unix_days() + 1);
    if next.year > 9999 {
        return None;
    }
    date.date = Some(next);
    Some(date.to_string())
}

fn ignored(
    doc: &Document<'_>,
    item: &Node<'_>,
    source: (&str, &str),
    default_expiry: Option<&str>,
    exceptions: &mut Exceptions<'_>,
) -> Option<()> {
    let (file, _) = source;
    let id = |s: &str| s.starts_with("RUSTSEC-") || s.starts_with("CVE-");
    match &item.value {
        Value::String(s) if id(s) => exceptions.push(source, "*", None, s, None, None),
        Value::Table(t) if file != AUDIT && doc.get(t, "id").is_some() => {
            if doc
                .entries(t)
                .any(|(k, _)| !matches!(k.name.as_ref(), "id" | "reason" | "expiry"))
            {
                return None;
            }
            let advisory = doc.string(t, "id").ok()??;
            if !id(advisory) {
                return None;
            }
            let reason = doc.string(t, "reason").ok()?;
            let expiry = match doc.string(t, "expiry").ok()? {
                None => default_expiry.map(str::to_owned),
                Some(text) => Some(expiry_date(text)?),
            };
            exceptions.push(source, "*", None, advisory, reason, expiry.as_deref());
        }
        _ if file != AUDIT => {
            let (name, version) = spec(doc, item)?;
            let version = version?;
            let req = crate::format::semver::VersionReq::parse(&version).ok()?;
            if !req.is_exact() || !matches!(req.comparators(), [c] if c.patch().is_some()) {
                return None;
            }
            let reason = if let Value::Table(t) = &item.value {
                if doc
                    .entries(t)
                    .any(|(k, _)| !matches!(k.name.as_ref(), "name" | "version" | "crate" | "reason"))
                {
                    return None;
                }
                doc.string(t, "reason").ok()?
            } else {
                None
            };
            exceptions.push(source, name, Some(&version), "yanked", reason, None);
        }
        _ => return None,
    }
    Some(())
}

/// Import has no reviews. Export compares every typed row in order after filling only the gaps in the Cargo entry.
#[derive(Default)]
pub(super) struct Exceptions<'a> {
    deadlines: Vec<(usize, &'a Exception)>,
    rows: Vec<String>,
    reviewed: &'a [Exception],
    reviews: Vec<Line>,
}

impl Exceptions<'_> {
    /// A missing reason also disables a supplied expiry. Report the date the reviewer must restore.
    fn push(
        &mut self,
        (file, path): (&str, &str),
        package: &str,
        version: Option<&str>,
        rule: &str,
        reason: Option<&str>,
        expires: Option<&str>,
    ) {
        let index = self.rows.len();
        let native = self.reviewed.get(index);
        let reason = reason
            .filter(|s| !s.trim().is_empty())
            .or_else(|| native.map(|e| e.reason.as_str()));
        let deadline = native.filter(|e| expires.is_none() && (e.relative || e.expires != 0));
        if let Some(row) = deadline {
            self.deadlines.push((index, row));
        }
        let missing = match (reason.is_none_or(placeholder), expires.is_none() && deadline.is_none()) {
            (true, true) => Some("`reason` and `expires`"),
            (true, false) => Some("`reason`"),
            (false, true) => Some("`expires`"),
            (false, false) => None,
        };
        if let Some(fields) = missing {
            let scope = match (package, version) {
                ("*", _) => String::new(),
                (_, Some(v)) => format!(" on {package:?} ({v})"),
                (_, None) => format!(" on {package:?}"),
            };
            let note = format!("the exception for {rule:?}{scope} is inactive");
            let restore = expires
                .map(|date| format!(" and restore `expires = {date}`"))
                .unwrap_or_default();
            let mut review = line("SR3003", file, path.to_owned(), &note);
            review.diagnostic = review.diagnostic.help(format!(
                "Remove obsolete exceptions from the Cargo policy before import. For an approved exception, supply {fields}{restore} \
                 in `subrosa.toml` at `policy.supply-chain.exceptions[{index}]`."
            ));
            self.reviews.push(review);
        }
        let expires = expires.filter(|_| missing.is_none()).unwrap_or("1970-01-01");
        let version = version.map(|v| format!(", version = {}", quote(v))).unwrap_or_default();
        let reason = reason.map_or_else(|| format!("imported from {file}. Review before use"), str::to_owned);
        self.rows.push(format!(
            "{{ package = {}{version}, rule = {}, reason = {}, expires = {expires} }}",
            quote(package),
            quote(rule),
            quote(&reason)
        ));
    }
}

pub(in crate::project) fn placeholder(reason: &str) -> bool {
    reason
        .strip_prefix("imported from ")
        .and_then(|s| s.strip_suffix(". Review before use"))
        .is_some_and(|file| file == AUDIT || DENY.contains(&file))
}
