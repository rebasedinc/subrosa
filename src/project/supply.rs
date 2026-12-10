//! The native policy for packages in a CI plan.

use crate::{
    digest::{B3, Sha256},
    format::{
        semver::VersionReq,
        state::persist,
        toml::{self, Document, Table, Value},
    },
};

/// Rules that apply to each required target and feature context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Supply {
    pub(crate) snapshot: Option<(String, Sha256)>,
    pub(crate) full_lock: bool,
    pub(crate) registry_advisories_only: bool,
    pub(crate) unknown_registries: Option<String>,
    pub(crate) unknown_git: Option<String>,
    pub(crate) orgs: Vec<String>,
    pub(crate) unmaintained: Option<String>,
    pub(crate) unsound: Option<String>,
    pub(crate) all_features: bool,
    pub(crate) no_default_features: bool,
    pub(crate) private_licenses: Option<Vec<String>>,
    pub(crate) build_scripts_workspace: bool,
    pub(crate) build_scripts: Option<Vec<String>>,
    pub(crate) skip_duplicates: Vec<Skip>,
    pub(crate) skip_forwarded_duplicates: bool,
    pub(crate) licenses: Option<Vec<String>>,
    pub(crate) registries: Option<Vec<String>>,
    pub(crate) git: Vec<String>,
    pub(crate) targets: Vec<String>,
    pub(crate) yanked: Option<String>,
    pub(crate) duplicates: Option<String>,
    pub(crate) wildcards: Option<String>,
    pub(crate) wildcard_paths: bool,
    pub(crate) unused_advisories: Option<String>,
    pub(crate) unused_licenses: Option<String>,
    pub(crate) unused_allowed_licenses: Option<String>,
    pub(crate) std_replacements: Option<String>,
    pub(crate) license_confidence: Option<u64>,
    pub(crate) clarifications: Vec<Clarification>,
    pub(crate) denied: Vec<Ban>,
    pub(crate) features: Vec<Features>,
    pub(crate) exceptions: Vec<Exception>,
}

/// A duplicate exemption covers one package, or its dependencies through the selected depth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Skip {
    pub(crate) package: String,
    pub(crate) version: Option<VersionReq>,
    pub(crate) depth: Option<u32>,
}
persist!(Skip {
    package,
    version,
    depth
});

/// A reviewed SPDX expression for one exact license file of one package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Clarification {
    pub(crate) package: String,
    pub(crate) file: String,
    pub(crate) digest: Option<B3>,
    pub(crate) xxh32: Option<u32>,
    pub(crate) expression: String,
}
persist!(Clarification {
    package,
    file,
    digest,
    xxh32,
    expression
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ban {
    pub(crate) duplicates: bool,
    pub(crate) package: String,
    pub(crate) version: Option<VersionReq>,
    pub(crate) via: Vec<String>,
    pub(crate) reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Features {
    pub(crate) package: String,
    pub(crate) allow: Vec<String>,
    pub(crate) deny: Vec<String>,
    pub(crate) exact: bool,
}

impl Features {
    /// Whether this rule excludes an enabled feature from the linked package.
    pub(crate) fn excludes(&self, feature: &str) -> bool {
        self.deny.iter().any(|f| f == feature)
            || ((self.exact || !self.allow.is_empty()) && !self.allow.iter().any(|f| f == feature))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Exception {
    pub(crate) package: String,
    pub(crate) rule: String,
    pub(crate) via: Vec<String>,
    pub(crate) reason: String,
    pub(crate) expires: i64,
}

persist!(Supply {
    snapshot,
    full_lock,
    registry_advisories_only,
    unknown_registries,
    unknown_git,
    orgs,
    unmaintained,
    unsound,
    all_features,
    no_default_features,
    private_licenses,
    build_scripts_workspace,
    build_scripts,
    skip_duplicates,
    skip_forwarded_duplicates,
    licenses,
    registries,
    git,
    targets,
    yanked,
    duplicates,
    wildcards,
    wildcard_paths,
    unused_advisories,
    unused_licenses,
    unused_allowed_licenses,
    std_replacements,
    license_confidence,
    clarifications,
    denied,
    features,
    exceptions
});
persist!(Ban {
    duplicates,
    package,
    version,
    via,
    reason
});
persist!(Features {
    package,
    allow,
    deny,
    exact
});
persist!(Exception {
    package,
    rule,
    via,
    reason,
    expires
});

impl Supply {
    pub(crate) fn registry(&self, source: &str) -> bool {
        self.registries
            .as_ref()
            .map_or(source == crate::source::CRATES_IO, |allowed| {
                allowed.iter().any(|id| id == source)
            })
    }

    pub(crate) fn git_source(&self, url: &str) -> bool {
        self.git.iter().any(|allowed| allowed == url)
            || crate::sys::net::client::Url::parse(url).is_ok_and(|parsed| {
                let owner = parsed
                    .path()
                    .trim_start_matches('/')
                    .split_once('/')
                    .map(|(owner, _)| owner);
                owner.is_some_and(|owner| {
                    self.orgs.iter().any(|org| {
                        org.split_once('/').is_some_and(|(host, group)| {
                            host.eq_ignore_ascii_case(parsed.host()) && group.eq_ignore_ascii_case(owner)
                        })
                    })
                })
            })
    }
}

/// Reads each policy key once. An unknown key cannot silently turn off a check.
pub(super) fn read(doc: &Document<'_>, table: &Table<'_>) -> Result<Supply, String> {
    let keys = |table: &Table<'_>, allowed: &[&str]| {
        doc.entries(table)
            .find(|(key, _)| !allowed.contains(&key.name.as_ref()))
            .map_or(Ok(()), |(key, _)| {
                Err(format!("unknown supply-chain key `{}`", key.name))
            })
    };
    let string = |table: &Table<'_>, name: &str| {
        doc.string(table, name)
            .ok()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| format!("`{name}` needs a nonempty string"))
    };
    let list = |table: &Table<'_>, name: &str| -> Result<Option<Vec<String>>, String> {
        doc.array(table, name)
            .map_err(|_| format!("`{name}` needs a list"))?
            .map(|arr| {
                doc.items(arr)
                    .map(|node| match &node.value {
                        Value::String(value) if !value.trim().is_empty() => Ok(value.to_string()),
                        _ => Err(format!("`{name}` needs nonempty strings")),
                    })
                    .collect()
            })
            .transpose()
    };
    keys(
        table,
        &[
            "snapshot",
            "scope",
            "registry-advisories-only",
            "unknown-registries",
            "unknown-git",
            "git-organizations",
            "unmaintained",
            "unsound",
            "all-features",
            "no-default-features",
            "private-licenses",
            "build-scripts",
            "build-scripts-workspace",
            "skip-duplicates",
            "skip-forwarded-duplicates",
            "licenses",
            "registries",
            "git",
            "targets",
            "deny",
            "features",
            "exceptions",
            "yanked",
            "duplicates",
            "wildcards",
            "wildcard-paths",
            "unused-advisories",
            "unused-licenses",
            "unused-allowed-licenses",
            "std-replacements",
            "license-confidence",
            "clarify",
        ],
    )?;
    let level = |name| -> Result<Option<String>, String> {
        match doc.string(table, name) {
            Ok(None) => Ok(None),
            Ok(Some(value @ ("allow" | "warn" | "deny"))) => Ok(Some(value.to_owned())),
            _ => Err(format!("`{name}` needs allow, warn, or deny")),
        }
    };
    let flag = |table: &Table, name: &str| match doc.get(table, name).map(|n| &n.value) {
        None => Ok(false),
        Some(Value::Boolean(value)) => Ok(*value),
        _ => Err(format!("`{name}` needs a boolean")),
    };
    let scope = |key| match doc.string(table, key) {
        Ok(None) => Ok(None),
        Ok(Some(value @ ("all" | "workspace" | "transitive" | "none"))) => Ok(Some(value.to_owned())),
        _ => Err(format!("`{key}` needs all, workspace, transitive, or none")),
    };
    let mut policy = Supply {
        unknown_registries: level("unknown-registries")?,
        unknown_git: level("unknown-git")?,
        orgs: list(table, "git-organizations")?.unwrap_or_default(),
        unmaintained: scope("unmaintained")?,
        unsound: scope("unsound")?,
        full_lock: match doc.string(table, "scope") {
            Ok(None | Some("plans")) => false,
            Ok(Some("full-lock")) => true,
            _ => return Err("`scope` needs plans or full-lock".into()),
        },
        all_features: flag(table, "all-features")?,
        no_default_features: flag(table, "no-default-features")?,
        private_licenses: list(table, "private-licenses")?,
        build_scripts: list(table, "build-scripts")?,
        build_scripts_workspace: doc.get(table, "build-scripts-workspace").is_none()
            || flag(table, "build-scripts-workspace")?,
        registry_advisories_only: flag(table, "registry-advisories-only")?,
        skip_forwarded_duplicates: flag(table, "skip-forwarded-duplicates")?,
        license_confidence: match doc.get(table, "license-confidence").map(|node| &node.value) {
            None => None,
            Some(Value::Float(v)) if (0.0..=1.0).contains(v) => Some(v.to_bits()),
            _ => return Err("`license-confidence` needs a number between zero and one".into()),
        },
        yanked: level("yanked")?,
        duplicates: level("duplicates")?,
        wildcards: level("wildcards")?,
        unused_advisories: level("unused-advisories")?,
        unused_licenses: level("unused-licenses")?,
        unused_allowed_licenses: level("unused-allowed-licenses")?,
        std_replacements: level("std-replacements")?,
        wildcard_paths: flag(table, "wildcard-paths")?,
        licenses: list(table, "licenses")?,
        registries: list(table, "registries")?,
        git: list(table, "git")?.unwrap_or_default(),
        targets: list(table, "targets")?.unwrap_or_default(),
        ..Supply::default()
    };
    if let Some(snapshot) = doc.table(table, "snapshot").map_err(|_| "`snapshot` needs a table")? {
        keys(snapshot, &["source", "sha256"])?;
        let source = string(snapshot, "source")?;
        if source.contains("://") && !source.starts_with("https://") {
            return Err("a snapshot source needs HTTPS or a file path".to_owned());
        }
        let hash = format!("sha256:{}", string(snapshot, "sha256")?)
            .parse()
            .map_err(|_| "`sha256` needs 64 lowercase hex digits")?;
        policy.snapshot = Some((source, hash));
    }
    for key in ["deny", "features", "exceptions", "clarify", "skip-duplicates"] {
        let Some(entries) = doc
            .array(table, key)
            .map_err(|_| format!("`{key}` needs an array of tables"))?
        else {
            continue;
        };
        for node in doc.items(entries) {
            let Value::Table(entry) = &node.value else {
                return Err(format!("`{key}` needs tables"));
            };
            let package = string(entry, "package")?;
            let version = || {
                doc.string(entry, "version")
                    .map_err(|_| "invalid package version")?
                    .map(VersionReq::parse)
                    .transpose()
                    .map_err(|_| "invalid package version range")
            };
            match key {
                "skip-duplicates" => {
                    keys(entry, &["package", "version", "depth"])?;
                    let depth = match doc.get(entry, "depth").map(|v| &v.value) {
                        None => None,
                        Some(Value::Integer(n)) => Some(u32::try_from(*n).map_err(|_| "invalid dependency depth")?),
                        _ => return Err("invalid dependency depth".into()),
                    };
                    policy.skip_duplicates.push(Skip {
                        package,
                        version: version()?,
                        depth,
                    });
                }
                "clarify" => {
                    keys(entry, &["package", "file", "blake3", "xxh32", "expression"])?;
                    let file = string(entry, "file")?;
                    if !std::path::Path::new(&file)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                        || file.contains(['\\', ':'])
                    {
                        return Err("a clarification needs a file inside its package".into());
                    }
                    let (digest, xxh32) = match (doc.get(entry, "blake3"), doc.get(entry, "xxh32").map(|n| &n.value)) {
                        (Some(_), None) => (
                            Some(
                                format!("b3:{}", string(entry, "blake3")?)
                                    .parse()
                                    .map_err(|_| "`blake3` needs 64 lowercase hex digits")?,
                            ),
                            None,
                        ),
                        (None, Some(Value::Integer(n))) => (
                            None,
                            Some(u32::try_from(*n).map_err(|_| "`xxh32` needs an unsigned 32-bit value")?),
                        ),
                        _ => return Err("a clarification needs one file checksum".into()),
                    };
                    let expression = string(entry, "expression")?;
                    if !licensed(&expression, |_| true) {
                        return Err("a clarification needs an SPDX expression".into());
                    }
                    policy.clarifications.push(Clarification {
                        package,
                        file,
                        digest,
                        xxh32,
                        expression,
                    });
                }
                "deny" => {
                    keys(entry, &["package", "version", "via", "reason", "duplicates"])?;
                    policy.denied.push(Ban {
                        duplicates: flag(entry, "duplicates")?,
                        package,
                        version: version()?,
                        via: list(entry, "via")?.unwrap_or_default(),
                        reason: string(entry, "reason")?,
                    });
                }
                "features" => {
                    keys(entry, &["package", "allow", "deny", "exact"])?;
                    let exact = match doc.get(entry, "exact").map(|node| &node.value) {
                        None => false,
                        Some(Value::Boolean(b)) => *b,
                        _ => return Err("`exact` needs a boolean".into()),
                    };
                    policy.features.push(Features {
                        package,
                        allow: list(entry, "allow")?.unwrap_or_default(),
                        deny: list(entry, "deny")?.unwrap_or_default(),
                        exact,
                    });
                }
                _ => {
                    keys(entry, &["package", "rule", "via", "reason", "expires"])?;
                    let date = match doc.get(entry, "expires").map(|node| &node.value) {
                        Some(Value::Datetime(d)) => Some(*d),
                        Some(Value::String(s)) => toml::Datetime::parse(s),
                        _ => None,
                    }
                    .filter(|d| d.time.is_none())
                    .and_then(|d| d.date)
                    .ok_or("a supply-chain exception needs an expiry date")?;
                    policy.exceptions.push(Exception {
                        package,
                        rule: string(entry, "rule")?,
                        via: list(entry, "via")?.unwrap_or_default(),
                        reason: string(entry, "reason")?,
                        expires: date.unix_days() * 86_400,
                    });
                }
            }
        }
    }
    Ok(policy)
}

/// The first stable replacement of a crates.io package. The version is its first Rust 1.x minor.
/// Source: rust-lang/std-replacement-data at 95e75b11d96b1e7cbcfcd12677ebc29ee6bc9bfa (MIT or Apache-2.0).
pub(crate) fn replacement(name: &str) -> Option<(u64, &'static str)> {
    Some(match name {
        "array-init" => (63, "core::array::from_fn"),
        "assert_matches" => (96, "std::assert_matches!"),
        "atty" => (70, "std::io::IsTerminal"),
        "cfg-if" => (95, "std::cfg_select!"),
        "clamp" => (70, "core::Ord::clamp, core::f32::clamp, core::f64::clamp"),
        "cstr" => (77, r#"c"...""#),
        "cstr_core" => (64, "core::ffi::CStr"),
        "cty" => (64, "core::ffi"),
        "home" => (87, "std::env::home_dir"),
        "ilog" => (67, "core::primitive::u32::ilog2"),
        "integer-sqrt" => (84, "core::primitive::u32::isqrt"),
        "io-lifetimes" => (66, "std::os::fd::BorrowedFd"),
        "is-terminal" => (70, "std::io::IsTerminal"),
        "is_sorted" => (82, "core::iter::Iterator::is_sorted"),
        "lazy_static" => (80, "std::sync::LazyLock"),
        "lazycell" => (70, "std::cell::OnceCell"),
        "matches" => (42, "std::matches!"),
        "maybe-uninit" => (36, "std::mem::MaybeUninit"),
        "memoffset" => (77, "core::mem::offset_of!"),
        "no-std-net" => (77, "core::net::Ipv4Addr"),
        "nodrop" => (20, "core::mem::ManuallyDrop"),
        "num_cpus" => (59, "std::thread::available_parallelism"),
        "once_cell" => (70, "std::sync::OnceLock"),
        "os_pipe" => (87, "std::io::pipe"),
        "pin-utils" => (68, "core::pin::pin!"),
        "retain_mut" => (61, "alloc::vec::Vec::retain_mut"),
        "sptr" => (84, "core::primitive::pointer::addr"),
        "void" => (34, "core::convert::Infallible"),
        _ => return None,
    })
}

/// Identifies a license file by the Dice score of its adjacent word pairs.
/// SPDX license-list-data supplies the reference texts. An unknown file needs a digest-pinned clarification.
pub(crate) fn identify(text: &str, threshold: f64) -> Option<&'static str> {
    const TEXTS: [(&str, &str); 6] = [
        ("Apache-2.0", include_str!("licenses/Apache-2.0")),
        ("BSD-3-Clause", include_str!("licenses/BSD-3-Clause")),
        ("GPL-3.0-only", include_str!("licenses/GPL-3.0-only")),
        ("ISC", include_str!("licenses/ISC")),
        ("MIT", include_str!("licenses/MIT")),
        ("NCSA", include_str!("licenses/NCSA")),
    ];
    fn pairs(text: &str) -> Vec<(&str, &str)> {
        let mut words = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
        let Some(mut first) = words.next() else {
            return Vec::new();
        };
        let mut pairs = Vec::new();
        for next in words {
            pairs.push((first, next));
            first = next;
        }
        pairs.sort_unstable();
        pairs
    }
    static CANONICAL: std::sync::LazyLock<[String; TEXTS.len()]> =
        std::sync::LazyLock::new(|| TEXTS.map(|(_, text)| text.to_lowercase()));
    static REFERENCES: std::sync::LazyLock<[Vec<(&str, &str)>; TEXTS.len()]> =
        std::sync::LazyLock::new(|| CANONICAL.each_ref().map(|text| pairs(text)));
    let text = text.to_lowercase();
    let sample = pairs(&text);
    if sample.is_empty() {
        return None;
    }
    let mut best = None;
    let mut highest = 0.0;
    for ((id, _), reference) in TEXTS.into_iter().zip(REFERENCES.iter()) {
        let (mut left, mut right, mut same) = (0, 0, 0u32);
        while left < sample.len() && right < reference.len() {
            match sample[left].cmp(&reference[right]) {
                std::cmp::Ordering::Equal => {
                    left += 1;
                    right += 1;
                    same += 1;
                }
                std::cmp::Ordering::Less => left += 1,
                std::cmp::Ordering::Greater => right += 1,
            }
        }
        let count = u32::try_from(sample.len() + reference.len()).ok()?;
        let score = 2.0 * f64::from(same) / f64::from(count);
        if score > highest {
            highest = score;
            best = Some(id);
        } else if score == highest {
            best = None;
        }
    }
    best.filter(|_| highest >= threshold)
}

/// The first deprecated identifier in an expression, from the SPDX License List 3.29.0.
pub(crate) fn deprecated(expression: &str) -> Option<&str> {
    expression
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, '(' | ')' | '/'))
        .find(|id| {
            matches!(
                *id,
                "AGPL-1.0"
                    | "AGPL-3.0"
                    | "BSD-2-Clause-FreeBSD"
                    | "BSD-2-Clause-NetBSD"
                    | "GFDL-1.1"
                    | "GFDL-1.2"
                    | "GFDL-1.3"
                    | "GPL-1.0"
                    | "GPL-1.0+"
                    | "GPL-2.0"
                    | "GPL-2.0+"
                    | "GPL-2.0-with-GCC-exception"
                    | "GPL-2.0-with-autoconf-exception"
                    | "GPL-2.0-with-bison-exception"
                    | "GPL-2.0-with-classpath-exception"
                    | "GPL-2.0-with-font-exception"
                    | "GPL-3.0"
                    | "GPL-3.0+"
                    | "GPL-3.0-with-GCC-exception"
                    | "GPL-3.0-with-autoconf-exception"
                    | "LGPL-2.0"
                    | "LGPL-2.0+"
                    | "LGPL-2.1"
                    | "LGPL-2.1+"
                    | "LGPL-3.0"
                    | "LGPL-3.0+"
                    | "Net-SNMP"
                    | "Nokia-Qt-exception-1.1"
                    | "Nunit"
                    | "StandardML-NJ"
                    | "bzip2-1.0.5"
                    | "eCos-2.0"
                    | "wxWindows"
            )
        })
}

/// Evaluates an SPDX expression against the allowed license identifiers and exact WITH exceptions.
/// A slash is the legacy Cargo spelling of OR. Invalid syntax and unreviewed identifiers fail closed.
pub fn licensed(expression: &str, allowed: impl Fn(&str) -> bool) -> bool {
    // Limit nesting, token count and input length before evaluating package metadata.
    if expression.len() > 16_384 {
        return false;
    }
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < expression.len() {
        let start = at;
        let b = expression.as_bytes()[at];
        at += 1;
        if b.is_ascii_whitespace() {
            continue;
        }
        if b.is_ascii_alphanumeric() {
            while at < expression.len()
                && (expression.as_bytes()[at].is_ascii_alphanumeric() || b".-+:".contains(&expression.as_bytes()[at]))
            {
                at += 1;
            }
        } else if !b"()/".contains(&b) {
            return false;
        }
        let Some(token) = expression.get(start..at) else {
            return false;
        };
        tokens.push(token);
        if tokens.len() > 1024 {
            return false;
        }
    }
    fn expr(tokens: &mut &[&str], minimum: u8, depth: u8, allowed: &impl Fn(&str) -> bool) -> Option<bool> {
        if depth > 32 {
            return None;
        }
        let (first, rest) = tokens.split_first()?;
        *tokens = rest;
        let mut value = match *first {
            "(" => {
                let value = expr(tokens, 0, depth + 1, allowed)?;
                let (")", rest) = tokens.split_first().map(|(s, r)| (*s, r))? else {
                    return None;
                };
                *tokens = rest;
                value
            }
            "AND" | "OR" | "WITH" | ")" | "/" => return None,
            id => {
                if let ["WITH", exception, rest @ ..] = *tokens {
                    if matches!(*exception, "AND" | "OR" | "WITH" | "(" | ")" | "/") {
                        return None;
                    }
                    *tokens = rest;
                    allowed(&format!("{id} WITH {exception}"))
                } else {
                    allowed(id)
                }
            }
        };
        while let Some((&op, rest)) = tokens.split_first() {
            let precedence = match op {
                "AND" => 2,
                "OR" | "/" => 1,
                _ => break,
            };
            if precedence < minimum {
                break;
            }
            *tokens = rest;
            let rhs = expr(tokens, precedence + 1, depth + 1, allowed)?;
            value = if op == "AND" { value && rhs } else { value || rhs };
        }
        Some(value)
    }
    let mut tokens = tokens.as_slice();
    expr(&mut tokens, 0, 0, &allowed) == Some(true) && tokens.is_empty()
}

#[cfg(test)]
mod tests {
    use super::licensed;

    /// SPDX permits either side of OR, requires both sides of AND, and binds WITH to one license.
    #[test]
    fn license_decisions_respect_precedence_and_exceptions() {
        let allow = |id: &str| matches!(id, "MIT" | "Apache-2.0 WITH LLVM-exception");
        for (expression, expected) in [
            ("MIT OR ISC AND BSD-3-Clause", true),
            ("(MIT OR ISC) AND BSD-3-Clause", false),
            ("ISC/MIT", true),
            ("Apache-2.0 WITH LLVM-exception", true),
            ("Apache-2.0", false),
            ("MIT WITH LLVM-exception", false),
            ("MIT OR", false),
            ("MIT ISC", false),
            ("MIT OR (", false),
            ("MIT OR «", false),
        ] {
            assert_eq!(licensed(expression, allow), expected, "{expression}");
        }
    }
}
