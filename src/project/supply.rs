//! The native policy for packages in a CI plan.

use super::{
    Load, NamedCompiler, Root,
    manifest::{ManifestKey, has, key},
};
use crate::{
    digest::{B3, Sha256},
    engine::{Cx, Failure},
    format::{
        cfg::Condition,
        semver::VersionReq,
        state::persist,
        toml::{self, Document, Table, Value},
    },
    toolchain,
};

/// Rules that apply to each required target and feature context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Supply {
    pub(crate) snapshot: Option<(String, Sha256)>,
    pub(crate) cargo_vet: bool,
    pub(crate) require_reviews: Vec<String>,
    pub(crate) advisory_sources: Vec<String>,
    pub(crate) max_snapshot_age: Option<(i64, u32)>,
    pub(crate) snapshot_expires: Option<i64>,
    pub(crate) exclude_dev: bool,
    pub(crate) exclude_unpublished: bool,
    pub(crate) audit_full_lock: bool,
    pub(crate) audit: Option<Box<Audit>>,
    pub(crate) graph_exclude: Vec<Exclusion>,
    pub(crate) target_features: Vec<(String, Vec<String>)>,
    pub(crate) license_exclude_dev: bool,
    pub(crate) license_exclude_build: bool,
    pub(crate) duplicates_exclude_dev: bool,
    pub(crate) full_lock: bool,
    pub(crate) registry_advisories_only: bool,
    pub(crate) unknown_registries: Option<String>,
    pub(crate) unknown_git: Option<String>,
    pub(crate) unused_allowed_source: Option<String>,
    pub(crate) unused_allowed_org: Option<String>,
    pub(crate) workspace_defaults: Option<String>,
    pub(crate) external_defaults: Option<String>,
    pub(crate) graph_features: Vec<String>,
    pub(crate) private_sources: Vec<String>,
    pub(crate) license_sources: Vec<String>,
    pub(crate) git_spec: Option<String>,
    pub(crate) orgs: Vec<String>,
    pub(crate) unmaintained: Option<String>,
    pub(crate) unsound: Option<String>,
    pub(crate) all_features: bool,
    pub(crate) no_default_features: bool,
    pub(crate) private_licenses: Option<Vec<String>>,
    pub(crate) scan: Option<Box<Scan>>,
    pub(crate) build_scripts_workspace: bool,
    pub(crate) build_scripts: Option<Vec<String>>,
    pub(crate) skip_duplicates: Vec<Skip>,
    pub(crate) skip_forwarded_duplicates: bool,
    pub(crate) licenses: Option<Vec<String>>,
    pub(crate) registries: Option<Vec<String>>,
    pub(crate) git: Vec<String>,
    pub(crate) external_paths: Vec<String>,
    pub(crate) targets: Vec<String>,
    pub(crate) yanked: Option<String>,
    pub(crate) patched: Option<String>,
    pub(crate) workspace_duplicates: Option<String>,
    pub(crate) workspace_unused: Option<String>,
    pub(crate) workspace_skip_paths: bool,
    pub(crate) duplicates: Option<String>,
    pub(crate) wildcards: Option<String>,
    pub(crate) wildcard_paths: bool,
    pub(crate) unused_advisories: Option<String>,
    pub(crate) unused_licenses: Option<String>,
    pub(crate) unused_allowed_licenses: Option<String>,
    pub(crate) std_replacements: Option<String>,
    pub(crate) std_scope: Option<String>,
    pub(crate) std_ignore_rust_version: Option<String>,
    pub(crate) std_rust_minor: Option<u64>,
    pub(crate) license_confidence: Option<u64>,
    pub(crate) clarifications: Vec<Clarification>,
    pub(crate) allow: Vec<(String, Option<VersionReq>)>,
    pub(crate) allow_workspace: bool,
    pub(crate) denied: Vec<Ban>,
    pub(crate) features: Vec<Features>,
    pub(crate) exceptions: Vec<Exception>,
}

/// Cargo Audit checks registry packages independently of cargo-deny's graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Audit {
    pub(crate) only: bool,
    pub(crate) os: Vec<String>,
    pub(crate) arch: Vec<String>,
    pub(crate) denied: Vec<String>,
    pub(crate) skip_yanks: bool,
}
persist!(Audit {
    only,
    os,
    arch,
    denied,
    skip_yanks
});

impl Audit {
    pub(crate) fn denies(&self, kind: &str) -> bool {
        self.denied.iter().any(|k| k == "warnings" || k == kind)
    }
}

/// The executable policy in the preserved cargo-deny file. Only the full lock supplies its graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Scan {
    pub(crate) dependencies: bool,
    pub(crate) archives: bool,
    pub(crate) interpreted: String,
    pub(crate) extensions: Vec<String>,
    pub(crate) bypass: Vec<Bypass>,
}
persist!(Scan {
    dependencies,
    archives,
    interpreted,
    extensions,
    bypass
});

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Bypass {
    pub(crate) package: String,
    pub(crate) version: Option<VersionReq>,
    pub(crate) script: Option<Sha256>,
    pub(crate) features: Vec<String>,
    pub(crate) paths: Vec<(String, Option<Sha256>)>,
    pub(crate) globs: Vec<String>,
}
persist!(Bypass {
    package,
    version,
    script,
    features,
    paths,
    globs
});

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
    pub(crate) version: Option<VersionReq>,
    pub(crate) package: String,
    pub(crate) file: String,
    pub(crate) digest: Option<B3>,
    pub(crate) xxh32: Option<u32>,
    pub(crate) expression: String,
}

impl Clarification {
    pub(crate) fn applies(&self, name: &str, package: &super::Package) -> bool {
        self.package == name
            && self
                .version
                .as_ref()
                .is_none_or(|req| package.version.as_ref().is_some_and(|v| req.matches(v)))
    }
}
persist!(Clarification {
    version,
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
    pub(crate) version: Option<VersionReq>,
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
    pub(crate) version: Option<VersionReq>,
    pub(crate) package: String,
    pub(crate) rule: String,
    pub(crate) via: Vec<String>,
    pub(crate) reason: String,
    /// Absolute Unix seconds, or days after publication until the advisory set supplies the actual date.
    pub(crate) expires: i64,
    pub(crate) relative: bool,
}

persist!(Supply {
    snapshot,
    cargo_vet,
    require_reviews,
    advisory_sources,
    max_snapshot_age,
    snapshot_expires,
    exclude_dev,
    exclude_unpublished,
    audit_full_lock,
    audit,
    graph_exclude,
    target_features,
    license_exclude_dev,
    license_exclude_build,
    duplicates_exclude_dev,
    full_lock,
    registry_advisories_only,
    unknown_registries,
    unknown_git,
    unused_allowed_source,
    unused_allowed_org,
    workspace_defaults,
    external_defaults,
    graph_features,
    private_sources,
    license_sources,
    git_spec,
    orgs,
    unmaintained,
    unsound,
    all_features,
    no_default_features,
    private_licenses,
    scan,
    build_scripts_workspace,
    build_scripts,
    skip_duplicates,
    skip_forwarded_duplicates,
    licenses,
    registries,
    git,
    external_paths,
    targets,
    yanked,
    patched,
    workspace_duplicates,
    workspace_unused,
    workspace_skip_paths,
    duplicates,
    wildcards,
    wildcard_paths,
    unused_advisories,
    unused_licenses,
    unused_allowed_licenses,
    std_replacements,
    std_scope,
    std_ignore_rust_version,
    std_rust_minor,
    license_confidence,
    clarifications,
    allow,
    allow_workspace,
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
    version,
    package,
    allow,
    deny,
    exact
});
persist!(Exception {
    version,
    package,
    rule,
    via,
    reason,
    expires,
    relative
});

pub(crate) const GIT_SPECS: [&str; 4] = ["any", "branch", "tag", "rev"];

/// The parser and the manifest reference use the same key tables.
pub(super) const KEYS: &[ManifestKey] = &[
    key(
        "cargo-policy",
        "Keep Cargo audit scope until enforcement. Preserve converted policy files for executable scans, cargo-audit and export.",
    ),
    key(
        "snapshot",
        "Pin a RustSec archive by SHA-256. A pin takes precedence over refreshed data.",
    ),
    key(
        "cargo-vet",
        "Apply the local Cargo Vet policy, audit history and locked imports to the full lock.",
    ),
    key(
        "require-reviews",
        "Require these signed review criteria for each registry archive in the full lock.",
    ),
    key(
        "advisory-sources",
        "Require these HTTPS origins in a signed team snapshot. Machine settings approve the sources and publisher.",
    ),
    key(
        "max-snapshot-age",
        "Set the maximum snapshot age in seconds or as an ISO 8601 duration. For a pin, use `snapshot.expires`.",
    ),
    key(
        "exclude-dev",
        "Exclude development dependencies from the cargo-deny graph.",
    ),
    key(
        "exclude-unpublished",
        "Skip unpublished workspace members as roots. Keep reachable dependencies.",
    ),
    key(
        "audit-full-lock",
        "Check registry advisories across the full Cargo lock even when cargo-deny filters its graph.",
    ),
    key(
        "graph-exclude",
        "Exclude Cargo package specifications and dependencies reachable only through them.",
    ),
    key(
        "target-features",
        "Specify the target CPU features for each target triple in the Cargo graph.",
    ),
    key(
        "license-exclude-dev",
        "Skip licenses of development-only packages in the full lock.",
    ),
    key(
        "license-exclude-build",
        "Skip licenses of build-only packages in the full lock.",
    ),
    key(
        "duplicates-exclude-dev",
        "Skip development-only packages when checking duplicate versions in the full lock.",
    ),
    key(
        "scope",
        "Use `plans` (the default) for packages in the selected builds. Use `full-lock` to include every locked package.",
    ),
    key(
        "registry-advisories-only",
        "Set to true to check advisories only for packages from their registry.",
    ),
    key(
        "unknown-registries",
        "The level for an unlisted registry. Use `allow`, `warn`, or `deny` (the default).",
    ),
    key(
        "unknown-git",
        "The level for an unlisted Git source. Use `allow`, `warn`, or `deny` (the default).",
    ),
    key("unused-allowed-source", "The level for an unused allowed source."),
    key("unused-allowed-org", "The level for an unused Git organization."),
    key(
        "workspace-default-features",
        "The level for the enabled default feature of a member.",
    ),
    key(
        "external-default-features",
        "The level for the enabled default feature of a dependency outside the workspace.",
    ),
    key(
        "graph-features",
        "Features to include in an additional workspace plan for each target.",
    ),
    key(
        "private-sources",
        "Private registry or Git URL prefixes that can supply dependencies.",
    ),
    key(
        "private-license-sources",
        "Exact private sources exempt from license checks when private-licenses applies.",
    ),
    key(
        "required-git-spec",
        "The minimum Git reference. Use any, branch, tag or rev in increasing order.",
    ),
    key(
        "git-organizations",
        "Allowed Git organizations as a list of `host/owner` strings.",
    ),
    key(
        "unmaintained",
        "Which dependencies to check for unmaintained advisories. Use `all`, `workspace`, `transitive`, or `none`.",
    ),
    key(
        "unsound",
        "Which dependencies to check for unsound advisories. Use `all`, `workspace`, `transitive`, or `none`.",
    ),
    key("all-features", "Set to true to check plans with all features."),
    key(
        "no-default-features",
        "Set to true to check plans without default features.",
    ),
    key(
        "private-licenses",
        "Registry names for private packages exempt from license checks. An empty list exempts packages that cannot publish.",
    ),
    key(
        "build-scripts",
        "Package names allowed to run build scripts. Omit this list to permit all build scripts.",
    ),
    key(
        "build-scripts-workspace",
        "Whether the build script list also applies to workspace members. The default is true.",
    ),
    key(
        "skip-duplicates",
        "Package entries exempt from duplicate checks. Each entry can include a version range and dependency depth.",
    ),
    key(
        "skip-forwarded-duplicates",
        "Set to true to skip duplicates whose direct dependents all have the same name as the package.",
    ),
    key(
        "licenses",
        "Allowed SPDX license identifiers. The default list contains `MIT` and `Apache-2.0`.",
    ),
    key(
        "registries",
        "Allowed registry sources. The default list contains `crates-io`.",
    ),
    key("git", "Allowed Git source URLs."),
    key(
        "external-paths",
        "Exact package directories outside the workspace, relative to its root.",
    ),
    key("targets", "Target triples for the build plans to check."),
    key(
        "allow",
        "A nonempty list permits only the named packages and version ranges.",
    ),
    key(
        "allow-workspace",
        "Permit workspace members outside the package allowlist.",
    ),
    key(
        "deny",
        "Package restrictions by name, version range, and direct dependent.",
    ),
    key("features", "Allowed or denied features for a package."),
    key(
        "exceptions",
        "Exceptions by package and rule. Each entry needs a reason and an expiry date.",
    ),
    key(
        "patched",
        "Set the level for an ignored advisory when a compatible fix is available.",
    ),
    key(
        "yanked",
        "The level for a yanked package. Use `allow`, `warn`, or `deny` (the default).",
    ),
    key(
        "workspace-duplicates",
        "Set the level for repeated workspace dependencies without a shared declaration.",
    ),
    key(
        "workspace-unused",
        "Set the level for shared dependency declarations that no package uses.",
    ),
    key(
        "workspace-skip-paths",
        "Exclude path dependencies from the workspace duplicate check.",
    ),
    key(
        "duplicates",
        "The level for duplicate packages. Use `allow` (the default), `warn`, or `deny`.",
    ),
    key(
        "wildcards",
        "The level for wildcard dependency requirements. Use `allow` (the default), `warn`, or `deny`.",
    ),
    key(
        "wildcard-paths",
        "Set to true to permit wildcard requirements on private path dependencies.",
    ),
    key(
        "unused-advisories",
        "The level for unused advisory exceptions. Use `allow` (the default), `warn`, or `deny`.",
    ),
    key(
        "unused-licenses",
        "The level for unused license exceptions. Use `allow` (the default), `warn`, or `deny`.",
    ),
    key(
        "unused-allowed-licenses",
        "The level for unused entries in `licenses`. Use `allow` (the default), `warn`, or `deny`.",
    ),
    key(
        "std-replacements",
        "The level for dependencies with a standard library replacement. Use `allow` (the default), `warn`, or `deny`.",
    ),
    key(
        "std-scope",
        "Check dependencies of workspace members (workspace), other packages (transitive), all packages (all) or none.",
    ),
    key(
        "std-ignore-rust-version",
        "Ignore the minimum Rust version for workspace, transitive, all or none of the dependents.",
    ),
    key(
        "std-rust-version",
        "The minimum Rust version for a dependent without a declared minimum.",
    ),
    key(
        "license-confidence",
        "The minimum score for identifying a license from its file. Give a decimal number from 0.0 to 1.0.",
    ),
    key(
        "clarify",
        "Reviewed license expressions for specific package files and checksums.",
    ),
];
pub(super) const SNAPSHOT: &[ManifestKey] = &[
    key("expires", "The optional date when this pin expires at midnight UTC."),
    key("source", "The HTTPS URL or file path of the RustSec archive."),
    key(
        "sha256",
        "The SHA-256 digest of the archive as 64 lowercase hexadecimal digits.",
    ),
];
const PACKAGE: ManifestKey = key("package", "The package name.");
const VERSION: ManifestKey = key("version", "The optional package version requirement.");
const VIA: ManifestKey = key("via", "The direct dependents that restrict the scope of this entry.");
const REASON: ManifestKey = key("reason", "Why the rule applies.");
pub(super) const DENY: &[ManifestKey] = &[
    PACKAGE,
    VERSION,
    VIA,
    REASON,
    key(
        "duplicates",
        "Set to true to apply this ban to duplicate versions of the package.",
    ),
];
pub(super) const FEATURES: &[ManifestKey] = &[
    PACKAGE,
    VERSION,
    key("allow", "Feature names that the policy permits."),
    key("deny", "Feature names that the policy prohibits."),
    key(
        "exact",
        "Set to true to require the enabled features to match the allowed list.",
    ),
];
pub(super) const EXCEPTIONS: &[ManifestKey] = &[
    PACKAGE,
    VERSION,
    VIA,
    REASON,
    key("rule", "The rule or advisory identifier that the exception covers."),
    key(
        "expires",
        "The date the exception ends. Advisory exceptions also accept a duration such as `\"P30D\"` from publication.",
    ),
];
pub(super) const CLARIFY: &[ManifestKey] = &[
    PACKAGE,
    VERSION,
    key("file", "The license file path inside the package."),
    key(
        "blake3",
        "The BLAKE3 digest as 64 lowercase hexadecimal digits. Supply exactly one checksum.",
    ),
    key(
        "xxh32",
        "The unsigned 32-bit checksum used by cargo-deny. Supply exactly one checksum.",
    ),
    key(
        "expression",
        "The reviewed SPDX license expression for those file contents.",
    ),
];
pub(super) const SKIP: &[ManifestKey] = &[
    PACKAGE,
    VERSION,
    key(
        "depth",
        "The dependency depth to exempt, counting the named package as level one. Omit it to exempt only that package.",
    ),
];

impl Supply {
    /// A Cargo workspace without policy files already has these audit settings.
    pub(crate) fn cargo_defaults(&self) -> bool {
        *self
            == Self {
                full_lock: true,
                registry_advisories_only: true,
                build_scripts_workspace: true,
                ..Self::default()
            }
    }

    pub(crate) fn yank_level(&self) -> &str {
        let explicit = self.yanked.as_deref();
        let Some(audit) = &self.audit else {
            return explicit.unwrap_or("deny");
        };
        if audit.skip_yanks || explicit == Some("deny") {
            explicit.unwrap_or("allow")
        } else if audit.denies("yanked") {
            "deny"
        } else {
            "warn"
        }
    }

    pub(crate) fn check_patches(&self) -> bool {
        self.patched.as_deref().is_some_and(|s| s != "allow")
            && self
                .exceptions
                .iter()
                .any(|e| e.rule.starts_with("RUSTSEC-") || e.rule.starts_with("CVE-"))
    }

    pub(crate) fn graph_filter(&self) -> bool {
        self.exclude_dev
            || self.exclude_unpublished
            || !self.graph_exclude.is_empty()
            || !self.target_features.is_empty()
    }

    /// The facts of each target of the policy, with the CPU features that the policy lists for it. The compiler of
    /// `selection` gives them. With `root`, the one that the `[target]` entry of a target names gives those of that target.
    pub(crate) async fn judged(
        &self,
        cx: &mut Cx<'_>,
        selection: &toolchain::Selection,
        root: Option<&Root>,
    ) -> Result<Vec<toolchain::Facts>, Failure> {
        let mut targets = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            let named = match root {
                Some(root) => {
                    let context = cx.get::<Load>(root).await?.context(0, target);
                    (*cx.get::<NamedCompiler>(&(root.clone(), context)).await?).clone()
                }
                None => None,
            };
            let mut facts = toolchain::probed(cx, named.as_ref().unwrap_or(selection), target, None).await?;
            if let Some((_, features)) = self.target_features.iter().find(|(name, _)| name == target) {
                facts.cfg.retain(|(name, _)| name != "target_feature");
                let features = features.iter().map(|feature| Some(feature.clone()));
                facts
                    .cfg
                    .extend(features.map(|feature| ("target_feature".to_owned(), feature)));
            }
            targets.push(facts);
        }
        Ok(targets)
    }
}

/// Whether one of `targets`, or with none any target, can have a dependency with the condition `when`. No build passes a
/// custom cfg, as in cargo-deny.
pub(crate) fn judges(targets: &[toolchain::Facts], when: &Condition) -> bool {
    !when.never() && (targets.is_empty() || targets.iter().any(|facts| facts.holds(when, &|_, _| false)))
}

type Exclusion = (String, Option<crate::format::semver::Version>, Option<String>);

/// A Cargo graph exclusion requires an exact version and origin when given.
pub(super) fn exclusion(spec: &str) -> Option<Exclusion> {
    let (name_version, origin) = if spec.contains('/') {
        let (url, fragment) = spec
            .split_once('#')
            .map_or((spec, None), |(url, part)| (url, Some(part)));
        let (_, path) = url.split_once("://")?;
        let (_, last) = path.rsplit_once('/')?;
        if last.is_empty() || url.contains(['?', '@']) {
            return None;
        }
        let value = match fragment {
            Some(v) if v.starts_with(|c: char| c.is_ascii_digit()) => format!("{last}@{v}"),
            _ => fragment.unwrap_or(last).to_owned(),
        };
        (value, Some(url.to_owned()))
    } else {
        (spec.to_owned(), None)
    };
    let (name, version) = if let Some((name, v)) = name_version.split_once(['@', ':']) {
        (name, Some(crate::format::semver::Version::parse(v).ok()?))
    } else {
        (name_version.as_str(), None)
    };
    super::read::is_name(name).then(|| (name.to_owned(), version, origin))
}

/// Keep the transport and authority separate from the path. A final slash limits a grant to that subtree.
pub(crate) fn private_source(source: &str) -> Option<(String, &str)> {
    let source = source
        .strip_prefix("git+")
        .or_else(|| source.strip_prefix("sparse+"))
        .or_else(|| source.strip_prefix("registry+"))
        .unwrap_or(source);
    if source.contains(['?', '#']) {
        return None;
    }
    let (scheme, rest) = source.split_once("://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if path.split('/').any(|part| matches!(part, "." | "..")) {
        return None;
    }
    let key = if scheme.eq_ignore_ascii_case("ssh") {
        if authority
            .split_once('@')
            .is_some_and(|(user, host)| user.contains(':') || host.contains('@'))
        {
            return None;
        }
        let git = crate::vcs::Origin::parse(source, crate::vcs::Author::User).ok()?;
        let host = git.canonical().strip_prefix("ssh://")?.split('/').next()?;
        format!("ssh://{}", host.rsplit('@').next()?)
    } else {
        let url = crate::sys::net::client::Url::parse(source).ok()?;
        format!(
            "{}://{}:{}",
            if url.https() { "https" } else { "http" },
            url.host(),
            url.port()
        )
    };
    Some((key, path))
}

/// Cargo-deny uses 365 days per year and 30.43 days per month. Retain the fractional second for freshness checks.
pub(super) fn duration(duration: &str) -> Option<(i64, u32)> {
    let mut rest = duration.strip_prefix('P')?;
    let mut seconds = 0.0;
    let mut units = |rest: &mut &str, factors: &[(char, f64)]| -> Option<()> {
        for &(suffix, factor) in factors {
            let n = rest.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
            let (digits, unit) = rest.split_at_checked(n)?;
            if let Some(tail) = unit.strip_prefix(suffix) {
                seconds += digits.parse::<f64>().ok()? * factor;
                *rest = tail;
            }
        }
        Some(())
    };
    units(&mut rest, &[('Y', 31536000.0), ('M', 2629152.0), ('D', 86400.0)])?;
    if let Some(time) = rest.strip_prefix('T') {
        rest = time;
        units(&mut rest, &[('H', 3600.0), ('M', 60.0), ('S', 1.0)])?;
    }
    units(&mut rest, &[('W', 604800.0)])?;
    let duration = std::time::Duration::try_from_secs_f64(seconds).ok()?;
    let whole = i64::try_from(duration.as_secs()).ok()?;
    (rest.is_empty() && !duration.is_zero()).then_some((whole, duration.subsec_nanos()))
}

/// Reads each policy key once. An unknown key cannot silently turn off a check.
pub(super) fn read(doc: &Document<'_>, table: &Table<'_>) -> Result<Supply, String> {
    let keys = |table: &Table<'_>, allowed: &[ManifestKey]| {
        doc.entries(table)
            .find(|(key, _)| !has(allowed, &key.name))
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
    keys(table, KEYS)?;
    let [deny, audit] = super::import::supply::originals(doc, table)?;
    let audit = if let Some((file, text)) = audit {
        let original = toml::parse(text.as_bytes()).map_err(|_| format!("invalid Cargo policy in `{file}`"))?;
        if super::import::supply::missing_quiet(&original) {
            return Err(format!("missing `output.quiet` in `{file}`"));
        }
        let mut settings = Audit {
            only: deny.is_none(),
            ..Audit::default()
        };
        for (section, node) in original.entries(original.root()) {
            let Value::Table(fields) = &node.value else {
                return Err(format!("invalid section in `{file}`"));
            };
            for (key, value) in original.entries(fields) {
                let path = format!("{}.{}", section.name, key.name);
                if !matches!(
                    path.as_str(),
                    "advisories.ignore" | "database.path" | "database.url" | "database.git-fetch-with-cli"
                ) && !super::import::supply::audit_setting(&mut settings, &original, &path, value)
                {
                    return Err(format!("invalid `{path}` in `{file}`"));
                }
            }
        }
        Some(Box::new(settings))
    } else {
        None
    };
    let scan = if let Some((file, text)) = deny {
        let original = toml::parse(text.as_bytes()).map_err(|_| format!("invalid Cargo policy in `{file}`"))?;
        super::import::supply::scan(&original).map_err(|key| format!("invalid `bans.build.{key}` in `{file}`"))?
    } else {
        None
    };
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
    let date = |table| {
        match doc.get(table, "expires").map(|node| &node.value) {
            Some(Value::Datetime(d)) => Some(*d),
            Some(Value::String(s)) => toml::Datetime::parse(s),
            _ => None,
        }
        .filter(|d| d.time.is_none())
        .and_then(|d| d.date)
        .map(|d| d.unix_days() * 86_400)
    };
    let mut advisory_sources = list(table, "advisory-sources")?.unwrap_or_default();
    advisory_sources.sort_unstable();
    if advisory_sources.len() > crate::format::log::AdvisorySet::SOURCES
        || advisory_sources.windows(2).any(|pair| pair[0] == pair[1])
        || advisory_sources
            .iter()
            .any(|url| !crate::format::log::AdvisorySet::source(url))
    {
        return Err(
            "`advisory-sources` takes up to 32 distinct HTTPS origins without credentials, queries or fragments".into(),
        );
    }
    let mut policy = Supply {
        scan,
        audit,
        cargo_vet: flag(table, "cargo-vet")?,
        require_reviews: list(table, "require-reviews")?.unwrap_or_default(),
        advisory_sources,
        max_snapshot_age: match doc.get(table, "max-snapshot-age").map(|node| &node.value) {
            None => None,
            Some(Value::Integer(seconds @ 1..)) => Some((*seconds, 0)),
            Some(Value::String(s)) => Some(duration(s).ok_or("`max-snapshot-age` needs a positive duration")?),
            _ => return Err("`max-snapshot-age` needs a positive number of seconds".into()),
        },
        unknown_registries: level("unknown-registries")?,
        unknown_git: level("unknown-git")?,
        unused_allowed_source: level("unused-allowed-source")?,
        unused_allowed_org: level("unused-allowed-org")?,
        workspace_defaults: level("workspace-default-features")?,
        external_defaults: level("external-default-features")?,
        graph_features: list(table, "graph-features")?.unwrap_or_default(),
        private_sources: list(table, "private-sources")?.unwrap_or_default(),
        license_sources: list(table, "private-license-sources")?.unwrap_or_default(),
        git_spec: match doc.string(table, "required-git-spec") {
            Ok(None) => None,
            Ok(Some(value)) if GIT_SPECS.contains(&value) => Some(value.to_owned()),
            _ => return Err("`required-git-spec` needs any, branch, tag or rev".into()),
        },
        orgs: list(table, "git-organizations")?.unwrap_or_default(),
        unmaintained: scope("unmaintained")?,
        unsound: scope("unsound")?,
        exclude_dev: flag(table, "exclude-dev")?,
        exclude_unpublished: flag(table, "exclude-unpublished")?,
        audit_full_lock: flag(table, "audit-full-lock")?,
        graph_exclude: list(table, "graph-exclude")?
            .unwrap_or_default()
            .iter()
            .map(|spec| exclusion(spec).ok_or_else(|| format!("invalid Cargo package specification `{spec}`")))
            .collect::<Result<_, _>>()?,
        license_exclude_dev: flag(table, "license-exclude-dev")?,
        license_exclude_build: flag(table, "license-exclude-build")?,
        duplicates_exclude_dev: flag(table, "duplicates-exclude-dev")?,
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
        patched: level("patched")?,
        workspace_duplicates: level("workspace-duplicates")?,
        workspace_unused: level("workspace-unused")?,
        workspace_skip_paths: flag(table, "workspace-skip-paths")?,
        duplicates: level("duplicates")?,
        wildcards: level("wildcards")?,
        unused_advisories: level("unused-advisories")?,
        unused_licenses: level("unused-licenses")?,
        unused_allowed_licenses: level("unused-allowed-licenses")?,
        std_replacements: level("std-replacements")?,
        std_scope: scope("std-scope")?,
        std_ignore_rust_version: scope("std-ignore-rust-version")?,
        std_rust_minor: match doc.string(table, "std-rust-version") {
            Ok(None) => None,
            Ok(Some(s)) => Some(super::read::rust_release(s).ok_or("invalid `std-rust-version`")?.minor),
            Err(_) => return Err("`std-rust-version` needs a Rust release".into()),
        },
        wildcard_paths: flag(table, "wildcard-paths")?,
        licenses: list(table, "licenses")?,
        registries: list(table, "registries")?,
        git: list(table, "git")?.unwrap_or_default(),
        external_paths: list(table, "external-paths")?.unwrap_or_default(),
        targets: list(table, "targets")?.unwrap_or_default(),
        ..Supply::default()
    };
    if let Some(settings) = doc
        .table(table, "target-features")
        .map_err(|_| "expected a table of target features")?
    {
        for (key, _) in doc.entries(settings) {
            if !policy.targets.iter().any(|t| t == key.name.as_ref()) {
                return Err(format!("missing target `{}` in `targets`", key.name));
            }
            policy
                .target_features
                .push((key.name.to_string(), list(settings, &key.name)?.unwrap_or_default()));
        }
    }
    if (policy.graph_filter() || policy.audit_full_lock) && !policy.full_lock {
        return Err("Cargo graph filters require full-lock scope".into());
    }
    if policy.scan.is_some() && !policy.full_lock {
        return Err("executable checks require full-lock scope".into());
    }
    if policy.cargo_vet && !policy.full_lock {
        return Err("`cargo-vet` requires full-lock scope".into());
    }
    if !policy.require_reviews.is_empty() {
        policy.require_reviews.sort_unstable();
        if !policy.full_lock
            || policy.require_reviews.len() > 64
            || policy
                .require_reviews
                .iter()
                .any(|id| !crate::format::team::namespace_name(id))
            || policy.require_reviews.windows(2).any(|p| p[0] == p[1])
        {
            return Err("`require-reviews` needs full-lock scope and up to 64 distinct criterion names".into());
        }
    }
    if !policy.full_lock && (policy.workspace_duplicates.is_some() || policy.workspace_unused.is_some()) {
        return Err("workspace dependency checks require full-lock scope".into());
    }
    if !policy.full_lock
        && (policy.license_exclude_dev || policy.license_exclude_build || policy.duplicates_exclude_dev)
    {
        return Err("dependency class filters require `scope = \"full-lock\"`".into());
    }
    for url in &policy.private_sources {
        if private_source(url).is_none() {
            return Err(
                "`private-sources` needs HTTP, HTTPS or SSH URL prefixes without credentials, queries or fragments"
                    .into(),
            );
        }
    }
    for path in &policy.external_paths {
        if !path.starts_with("../") && path != ".."
            || path.contains(['\\', ':'])
            || path
                .split('/')
                .skip_while(|p| *p == "..")
                .any(|p| matches!(p, "" | "." | ".."))
        {
            return Err("`external-paths` needs relative paths that start with `..`".into());
        }
    }
    if let Some(snapshot) = doc.table(table, "snapshot").map_err(|_| "`snapshot` needs a table")? {
        keys(snapshot, SNAPSHOT)?;
        if policy.max_snapshot_age.is_some() {
            return Err("use `snapshot.expires` for a pin instead of `max-snapshot-age`".into());
        }
        if doc.get(snapshot, "expires").is_some() {
            policy.snapshot_expires = Some(date(snapshot).ok_or("`snapshot.expires` needs an expiry date")?);
        }
        let source = string(snapshot, "source")?;
        if source.contains("://") && !source.starts_with("https://") {
            return Err("a snapshot source needs HTTPS or a file path".to_owned());
        }
        let hash = format!("sha256:{}", string(snapshot, "sha256")?)
            .parse()
            .map_err(|_| "`sha256` needs 64 lowercase hex digits")?;
        policy.snapshot = Some((source, hash));
    }
    policy.allow_workspace = flag(table, "allow-workspace")?;
    for key in ["allow", "deny", "features", "exceptions", "clarify", "skip-duplicates"] {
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
                "allow" => {
                    keys(entry, &[PACKAGE, VERSION])?;
                    policy.allow.push((package, version()?));
                }
                "skip-duplicates" => {
                    keys(entry, SKIP)?;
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
                    keys(entry, CLARIFY)?;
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
                        version: version()?,
                        package,
                        file,
                        digest,
                        xxh32,
                        expression,
                    });
                }
                "deny" => {
                    keys(entry, DENY)?;
                    policy.denied.push(Ban {
                        duplicates: flag(entry, "duplicates")?,
                        package,
                        version: version()?,
                        via: list(entry, "via")?.unwrap_or_default(),
                        reason: string(entry, "reason")?,
                    });
                }
                "features" => {
                    keys(entry, FEATURES)?;
                    let exact = match doc.get(entry, "exact").map(|node| &node.value) {
                        None => false,
                        Some(Value::Boolean(b)) => *b,
                        _ => return Err("`exact` needs a boolean".into()),
                    };
                    policy.features.push(Features {
                        version: version()?,
                        package,
                        allow: list(entry, "allow")?.unwrap_or_default(),
                        deny: list(entry, "deny")?.unwrap_or_default(),
                        exact,
                    });
                }
                _ => {
                    keys(entry, EXCEPTIONS)?;
                    let rule = string(entry, "rule")?;
                    let version = version()?;
                    let via = list(entry, "via")?.unwrap_or_default();
                    if rule == "yanked"
                        && (!via.is_empty()
                            || version.as_ref().is_none_or(|v| {
                                !v.is_exact() || !matches!(v.comparators(), [c] if c.patch().is_some())
                            }))
                    {
                        return Err("a yanked exception needs an exact version and no `via`".into());
                    }
                    let (expires, relative) = if let Some(day) = date(entry) {
                        (day, false)
                    } else if (rule.starts_with("RUSTSEC-") || rule.starts_with("CVE-"))
                        && let Some(age) = doc.string(entry, "expires").ok().flatten().and_then(duration)
                    {
                        (age.0 / 86_400, true)
                    } else {
                        return Err("a supply-chain exception needs an expiry date or an advisory duration".into());
                    };
                    let reason = string(entry, "reason")?;
                    if (relative || expires != 0) && super::import::supply::placeholder(&reason) {
                        return Err(format!(
                            "replace the imported reason for `{package}` rule `{rule}` before setting its expiry"
                        ));
                    }
                    policy.exceptions.push(Exception {
                        version,
                        package,
                        rule,
                        via,
                        reason,
                        expires,
                        relative,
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
