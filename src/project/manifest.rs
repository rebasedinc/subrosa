//! One `subrosa.toml`, checked against the native manifest grammar and lowered into a draft.
//!
//! Lowering sees one file: every key, type, and value rule is checked here,
//! with a span. What needs other files (workspace defaults, which name
//! resolves where) is applied by [`super::Resolve`].

use std::{io, path::Path};

use super::{
    Allowance, Artifacts, Cfg, Cores, CrateKind, DepClass, DepSpec, Edition, EnvValue, Feature, FeaturePolicy, GitRef,
    Lint, Patch, Process, Profile, ProfileSettings, Requirement, Scope, Selector, Settings, Source, TargetFlags,
    TestGroup, TestSettings, Toolchain, discover,
    read::{self, Reader, feature_name, is_name, target_name},
    rustflags::{self, Home, Misplaced},
};
use crate::{
    diagnostic::{Diagnostic, closest},
    engine::exceeded,
    format::{
        cfg::{Class, Condition, Predicate, class},
        json::Writer,
        semver::{Bucket, Version},
        toml::{Datetime, Document, Key, Node, Span, Table, Value},
    },
    model::{
        Interner, Sym,
        hash::{FastMap, FastSet},
    },
    source::Location,
    toolchain::{Archive, Custom},
};

/// How a manifest is read, decided by discovery before lowering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Role {
    /// The manifest with `[workspace]`.
    #[default]
    Workspace,
    /// A package with no enclosing workspace: its own root.
    Lone,
    /// A workspace member.
    Member,
}

/// One manifest, lowered.
#[derive(Debug, Default)]
pub(super) struct Draft {
    pub(super) role: Role,
    /// Its path relative to the root, for diagnostics.
    pub(super) file: String,
    /// Its text, for diagnostics.
    pub(super) text: String,
    /// `[package]` and the tables that describe it.
    pub(super) package: Option<PackageDraft>,
    /// `[workspace]`.
    pub(super) workspace: Option<WorkspaceDraft>,
    /// Root-only tables.
    pub(super) settings: Settings,
    /// `[test]`, apart from `settings`, because only the runs of `sr test` read it.
    pub(super) test: TestSettings,
    /// Whether `[format] engine` selects rustfmt, apart from `settings`, because only a format reads it.
    pub(super) rustfmt: bool,
    /// Each tool, the library that supplies its version, and the binary to run.
    pub(super) tools: Vec<(Requirement, Option<Sym>, Option<Sym>)>,
    /// The default domain's requirements: `[workspace.deps]`, or a lone
    /// package's deps tables.
    pub(super) requirements: Vec<Requirement>,
}

impl Draft {
    /// An error pointing into this manifest.
    pub(super) fn error(&self, code: &'static str, span: Span, message: String, label: &str) -> Diagnostic {
        Diagnostic::error(code, message)
            .with_source(&self.file, self.text.as_str())
            .label(span.range(), label)
    }
}

/// A package as written.
#[derive(Debug)]
pub(super) struct PackageDraft {
    pub(super) name: String,
    /// The `[package]` header.
    pub(super) span: Span,
    /// Fields a workspace may default.
    pub(super) fields: Fields,
    /// `links`: the native library that its build script links.
    pub(super) links: Option<Sym>,
    /// `default-run`: the binary that `sr run` runs when the request names none, and where it is written.
    pub(super) default_run: Option<(Sym, Span)>,
    /// `discover`: the kinds that discovery finds. `None` finds each.
    pub(super) discover: Option<Vec<CrateKind>>,
    /// `test-layout = "cargo"`: the legacy form that keeps the test crates of Cargo, one for each file of `tests/`.
    pub(super) cargo_tests: bool,
    /// Every dependency entry.
    pub(super) uses: Vec<Use>,
    /// `[features]`.
    pub(super) features: Vec<Feature>,
    /// Named mutually exclusive feature groups.
    pub(super) feature_groups: Vec<(Sym, Vec<Sym>)>,
    /// `[cfg]`.
    pub(super) cfgs: Vec<Cfg>,
    /// `[crates.*]`.
    pub(super) crates: Vec<CrateDecl>,
    /// A member's own `[lints]`.
    pub(super) lints: Vec<Lint>,
    /// Whether a member takes no lint of the root: `[lints] workspace = false`.
    pub(super) apart: bool,
    /// `[policy] features`.
    pub(super) feature_policy: Option<FeaturePolicy>,
    /// `[policy] test-features`.
    pub(super) test_policy: Option<FeaturePolicy>,
    /// `[policy.targets]`.
    pub(super) target_policy: Vec<(String, FeaturePolicy)>,
    /// Feature entries that name dependencies, for checks that need their targets.
    pub(super) refs: Vec<Ref>,
}

/// The `[package]` fields that a member writes or takes from its workspace, which defaults those that [`WORKSPACE`]
/// lists.
#[derive(Clone, Debug, Default)]
pub(super) struct Fields {
    pub(super) version: Option<Version>,
    pub(super) publish: super::cargo::Field<super::cargo::Publish>,
    pub(super) edition: Option<Edition>,
    pub(super) rust_version: Option<String>,
    pub(super) license: Option<String>,
    pub(super) description: Option<String>,
    pub(super) repository: Option<String>,
    pub(super) homepage: Option<String>,
    pub(super) documentation: Option<String>,
    pub(super) keywords: Option<Vec<String>>,
    pub(super) categories: Option<Vec<String>>,
    pub(super) include: Option<Vec<String>>,
    pub(super) exclude: Option<Vec<String>>,
    /// `readme`: a path, or `None` for `false`.
    pub(super) readme: Option<Option<String>>,
    pub(super) license_file: Option<String>,
    /// `[package.metadata]` as JSON.
    pub(super) metadata: Option<String>,
}

impl Fields {
    /// These fields, each falling back to `defaults`.
    pub(super) fn or(&self, defaults: &Self) -> Self {
        let or = |own: &Option<Vec<String>>, default: &Option<Vec<String>>| own.clone().or_else(|| default.clone());
        Self {
            version: self.version.clone().or_else(|| defaults.version.clone()),
            publish: match &self.publish {
                super::cargo::Field::Inherited => defaults.publish.clone(),
                own => own.clone(),
            },
            edition: self.edition.or(defaults.edition),
            rust_version: self.rust_version.clone().or_else(|| defaults.rust_version.clone()),
            license: self.license.clone().or_else(|| defaults.license.clone()),
            description: self.description.clone().or_else(|| defaults.description.clone()),
            repository: self.repository.clone().or_else(|| defaults.repository.clone()),
            homepage: self.homepage.clone().or_else(|| defaults.homepage.clone()),
            documentation: self.documentation.clone().or_else(|| defaults.documentation.clone()),
            keywords: or(&self.keywords, &defaults.keywords),
            categories: or(&self.categories, &defaults.categories),
            include: or(&self.include, &defaults.include),
            exclude: or(&self.exclude, &defaults.exclude),
            readme: self.readme.clone(),
            license_file: self.license_file.clone(),
            metadata: self.metadata.clone(),
        }
    }
}

/// `[workspace]` as written.
#[derive(Debug, Default)]
pub(super) struct WorkspaceDraft {
    /// The entries of `members`: each pattern, and each `!` entry with its `!`.
    pub(super) members: Vec<String>,
    /// Package defaults.
    pub(super) defaults: Fields,
    /// `[domains.*]`.
    pub(super) domains: Vec<DomainDraft>,
    /// `[workspace.metadata]` as JSON, which subrosa reads none of and which sets no default for a member.
    pub(super) metadata: Option<String>,
}

/// One `[domains.<name>]`.
#[derive(Debug)]
pub(super) struct DomainDraft {
    pub(super) name: String,
    pub(super) root: Option<String>,
    pub(super) toolchain: Option<String>,
    pub(super) target: Option<String>,
    pub(super) profile: Option<String>,
    /// Patterns over the workspace's members.
    pub(super) members: Vec<String>,
    pub(super) requirements: Vec<Requirement>,
}

/// One `[crates.<name>]`.
#[derive(Debug)]
pub(super) struct CrateDecl {
    /// Its key in `crates`, either the name or `kind:name`.
    pub(super) key: String,
    pub(super) span: Span,
    /// One kind, or the library kinds that rustc builds from one root. Empty when not written.
    pub(super) kind: Vec<CrateKind>,
    pub(super) crate_types: Option<super::CrateTypes>,
    pub(super) path: Option<String>,
    pub(super) edition: Option<Edition>,
    /// Whether a test or bench crate links libtest's harness, when written.
    pub(super) harness: Option<(bool, Span)>,
    /// Whether `sr test` runs the crate, and the doctests of a library, when written.
    pub(super) test: Option<(bool, Span)>,
    pub(super) doctest: Option<(bool, Span)>,
    /// Whether `sr doc` documents the crate, when written.
    pub(super) doc: Option<(bool, Span)>,
    /// Features of this package the crate needs.
    pub(super) requires: Vec<(String, Span)>,
    /// The patterns of the compile-fail cases of a `ui` crate, then those of its pass cases, each with its `when`.
    pub(super) fail: Vec<(String, Span, Option<Condition>)>,
    pub(super) pass: Vec<(String, Span, Option<Condition>)>,
    /// Where the cases of a `ui` crate exist, and where they are ignored.
    pub(super) when: Option<Condition>,
    pub(super) ignore: Option<Condition>,
    /// The crate and the name of the test that a `ui` crate replaces, and the span of `replaces`.
    pub(super) replaces: Option<(String, String, Span)>,
}

impl CrateDecl {
    /// The target name that rustc receives.
    pub(super) fn name(&self) -> &str {
        self.key.split_once(':').map_or(&self.key, |(_, name)| name)
    }

    /// Whether a crate of `kind` can be the crate of this declaration: any kind when it gives none.
    pub(super) fn matches(&self, kind: CrateKind) -> bool {
        self.kind.first().is_none_or(|first| first.matches(kind))
    }
}

/// A dependency entry, before its name is resolved.
#[derive(Clone, Debug)]
pub(super) struct Use {
    /// The name the code uses.
    pub(super) name: String,
    /// The key, for diagnostics.
    pub(super) span: Span,
    pub(super) class: DepClass,
    /// The crate whose own `deps` declared it.
    pub(super) krate: Option<String>,
    /// The name resolved: `package`, or the key.
    pub(super) lookup: String,
    /// The requirement written with it, if any. If none, it names something in
    /// the workspace.
    pub(super) requirement: Option<Requirement>,
    /// The entry names its source explicitly. Without a requirement, that source is a workspace member.
    pub(super) sourced: bool,
    /// The features it requests, each with its span.
    pub(super) features: Vec<(String, Span)>,
    /// Each `--cfg` passed to it, with its span.
    pub(super) cfg: Vec<(String, Span)>,
    /// `default-features` as it writes it, which wins over that of a shared requirement.
    pub(super) default_features: Option<bool>,
    /// Everything else it sets. Resolution fills `features` and `cfg`.
    pub(super) spec: DepSpec,
}

/// A key of a table of `subrosa.toml`, with what it sets. The parse takes the keys of each table, and the reference
/// page of the keys gives each one (`sr debug reference manifest-keys`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManifestKey {
    /// The key, as a manifest writes it.
    pub(crate) name: &'static str,
    /// What it sets, in one or two sentences.
    pub(crate) summary: &'static str,
    /// Its values, when the parse takes only these words. Empty for each other key.
    pub(crate) values: &'static [&'static str],
}

/// The key `name`, which sets what `summary` tells.
pub(super) const fn key(name: &'static str, summary: &'static str) -> ManifestKey {
    ManifestKey {
        name,
        summary,
        values: &[],
    }
}

/// Whether `keys` holds a key with the name `name`.
pub(super) fn has(keys: &[ManifestKey], name: &str) -> bool {
    keys.iter().any(|key| key.name == name)
}

pub(crate) const TOP: &[ManifestKey] = &[
    key(
        "default-target",
        "The built-in target for commands that omit `--target`. The default is the host.",
    ),
    key(
        "subrosa-version",
        "The oldest release of subrosa that reads the project. An older subrosa reads no other key, and names this \
         release (SR1024).",
    ),
    key(
        "package",
        "The package of this manifest: its name, its version, and the facts of its registry page.",
    ),
    key(
        "workspace",
        "The members of the workspace, the packages that plain commands select, the shared dependencies, and the \
         defaults of each member.",
    ),
    key(
        "domains",
        "Each group of members with a lock and shared dependencies of its own, by name. `default` is the domain of the \
         workspace.",
    ),
    key(
        "deps",
        "Each dependency of the crates of the package, by the name that the code uses.",
    ),
    key(
        "test-deps",
        "Each dependency that only the test, bench, and example crates of the package use.",
    ),
    key("build-deps", "Each dependency of the build script of the package."),
    key(
        "features",
        "Enable a feature, `dep:x` or `dep:x/f`. Use `x/f` to forward `f` only when `x` is active.",
    ),
    key(
        "feature-groups",
        "Named groups of features that cannot share one build. A feature is in one group at most.",
    ),
    key(
        "cfg",
        "Each custom cfg that the crates of the package read, with its values. An empty list declares a cfg with no \
         value.",
    ),
    key(
        "crates",
        "Each crate of the package, by name. Use `kind:name` when targets of different kinds share a name.",
    ),
    key(
        "lints",
        "Set compiler lint levels for each first-party crate. Members can override them by name. \
         `cap-lints` limits compiler diagnostics after source directives. A `force-warn` rule or group ignores that limit.",
    ),
    key("profile", "Each profile, by name: the codegen settings of a build."),
    key("tools", "The host executables that the project locks independently."),
    key(
        "tasks",
        "The programs that generate files for this package or workspace.",
    ),
    key(
        "target",
        "The rustc flags and the test runner of each platform, by a condition such as `cfg(windows)`.",
    ),
    key(
        "toolchain",
        "The Rust toolchain of the project: its channel, its targets, and its components.",
    ),
    key(
        "toolchains",
        "Each custom toolchain, by name, with its release and its archive for each host. A lock domain selects one with \
         `toolchain`.",
    ),
    key("format", "The formatter of `sr fmt`."),
    key(
        "patch",
        "Source replacements for direct and transitive registry dependencies.",
    ),
    key(
        "registries",
        "Each alternative registry, by name, with the URL of its sparse index.",
    ),
    key(
        "vendor",
        "The directory that holds the sources of each lock, which `sr vendor` writes and each build reads.",
    ),
    key(
        "policy",
        "The rules of the dependencies, and the checks that `sr ci` runs.",
    ),
    key(
        "env",
        "Each environment variable that each action, each test, and the program of `sr run` get: a string, \
         `{ path = \"<path>\" }` below the root, or `{ git = \"revision\" }` for the commit, which only a compile gets.",
    ),
    key(
        "test",
        "The test limits, retries, reuse policy, inherited environment and groups for `sr test`.",
    ),
];
/// The keys of `TOP` that only the root manifest takes.
pub(crate) const ROOT_ONLY: &[&str] = &[
    "tools",
    "default-target",
    "subrosa-version",
    "workspace",
    "domains",
    "profile",
    "target",
    "toolchain",
    "toolchains",
    "patch",
    "registries",
    "vendor",
    "env",
    "test",
    "format",
];
const PACKAGE: &[ManifestKey] = &[
    key("name", "The name of the package, which `-p` takes."),
    key(
        "links",
        "The native library that the build script of the package links. Each domain can have one owner per library. \
         A program that links packages from several domains must also have one owner per library (`SR4030`).",
    ),
    key(
        "default-run",
        "The binary that `sr run` runs when the request names none.",
    ),
    key(
        "discover",
        "The crate kinds that the directory conventions find: `lib`, `bin`, `test`, `bench`, `example`, and `build`. \
         The default finds each kind.",
    ),
    ManifestKey {
        values: &["cargo"],
        ..key(
            "test-layout",
            "`cargo` keeps one test crate for each file of `tests/`, as Cargo builds them. A legacy form (SR1018).",
        )
    },
    key(
        "version",
        "The version of the package. A package that publishes needs one.",
    ),
    key(
        "publish",
        "Use true for any registry or a list for selected registries. The default is private.",
    ),
    ManifestKey {
        values: &["2015", "2018", "2021", "2024"],
        ..key(
            "edition",
            "The Rust edition of each crate of the package. The default is 2024.",
        )
    },
    key("rust-version", "The oldest Rust release that the package supports."),
    key("license", "The SPDX license expression of the package."),
    key("description", "One line about the package, for its registry page."),
    key("repository", "The URL of the source repository."),
    key("homepage", "The URL of the home page."),
    key("documentation", "The URL of the documentation."),
    key("keywords", "The keywords of the registry page."),
    key("categories", "The category slugs of the registry page."),
    key(
        "include",
        "The patterns of the only files that `sr package` takes, with the readme and the license file.",
    ),
    key(
        "exclude",
        "The patterns of files that `sr package` leaves out, including files that match `include`.",
    ),
    key(
        "readme",
        "The readme file, relative to the package, or `false` for none.",
    ),
    key("license-file", "The file of the license text, relative to the package."),
    key(
        "metadata",
        "A table for other tools. `sr doc` takes the features of `[package.metadata.docs.rs]`.",
    ),
];
const WORKSPACE: &[ManifestKey] = &[
    key(
        "members",
        "The root package belongs to the workspace automatically. A `.` places it in the member order. \
         A `*` segment matches one directory. An entry that starts with `!` names a \
         directory that holds no member.",
    ),
    key(
        "default-members",
        "The packages, by name, that plain `sr build`, `sr check`, and `sr test` select. The default selects each member.",
    ),
    key(
        "deps",
        "The shared requirement of each dependency, by name. A member entry that writes no source takes it.",
    ),
    key(
        "metadata",
        "A table for other tools. subrosa reads none of it, and it sets no default of a member.",
    ),
    key("version", "The default `version` of each member."),
    key("publish", "The default `publish` of each member."),
    key("edition", "The default `edition` of each member."),
    key("rust-version", "The default `rust-version` of each member."),
    key("license", "The default `license` of each member."),
    key("description", "The default `description` of each member."),
    key("repository", "The default `repository` of each member."),
    key("homepage", "The default `homepage` of each member."),
    key("documentation", "The default `documentation` of each member."),
    key("keywords", "The default `keywords` of each member."),
    key("categories", "The default `categories` of each member."),
    key("include", "The default `include` of each member."),
    key("exclude", "The default `exclude` of each member."),
];
const VERSION: ManifestKey = key("version", "The version requirement of the package.");
const REGISTRY_NAME: ManifestKey = key(
    "registry",
    "The registry of the package, by its name in `[registries]`. The default is `crates-io`.",
);
const GIT: ManifestKey = key("git", "The URL of the git repository of the package.");
const REV: ManifestKey = key("rev", "The commit of the git repository.");
const TAG: ManifestKey = key("tag", "The tag of the git repository.");
const BRANCH: ManifestKey = key("branch", "The branch of the git repository.");
const PATH: ManifestKey = key("path", "The directory of the package, relative to the manifest.");
/// The keys of a source: a version and a registry, a git repository with one reference, or a path.
const REQUIREMENT: &[ManifestKey] = &[VERSION, REGISTRY_NAME, GIT, REV, TAG, BRANCH, PATH];
const PATCH: &[ManifestKey] = &[
    VERSION,
    REGISTRY_NAME,
    GIT,
    REV,
    TAG,
    BRANCH,
    PATH,
    key("package", "The package to replace. The default is the entry key."),
    key("domain", "The resolution domain to patch. The default is all domains."),
    key("from", "The registry to patch. The default is all registries."),
];
const VERSION_FROM: ManifestKey = key("version-from", "The locked library whose exact version the tool takes.");
const TASK: &[ManifestKey] = &[
    key(
        "run",
        "The program and its arguments, in order. Subrosa runs the program directly.",
    ),
    key(
        "outputs",
        "The files in `OUT_DIR`. A workspace build also places each file under `target/` in the workspace.",
    ),
];
const TOOL_REQUIREMENT: &[ManifestKey] = &[
    VERSION,
    REGISTRY_NAME,
    GIT,
    REV,
    TAG,
    BRANCH,
    PATH,
    VERSION_FROM,
    key("bin", "The executable to run from this package."),
];
/// Each key of an entry of a shared table: a requirement, and the use keys that each use takes.
const SHARED: &[ManifestKey] = &[
    VERSION,
    REGISTRY_NAME,
    GIT,
    REV,
    TAG,
    BRANCH,
    PATH,
    key("features", "The features that each use takes."),
    key(
        "default-features",
        "Whether each use takes the `default` feature, unless the use writes its own value.",
    ),
];
/// Every key of a dependency table: a requirement and source, then the use.
const DEP: &[ManifestKey] = &[
    VERSION,
    REGISTRY_NAME,
    GIT,
    REV,
    TAG,
    BRANCH,
    PATH,
    key(
        "package",
        "The name of the package, when it differs from the name that the code uses.",
    ),
    key(
        "member",
        "The workspace member to use, even when a crate has the same name.",
    ),
    key("features", "The features that this use requests."),
    key("default-features", "`false` requests no `default` feature."),
    key(
        "optional",
        "`true` takes the dependency only when a feature enables `dep:x` or `dep:x/f`.",
    ),
    key(
        "public",
        "`true` tells that the public API of the package names types of the dependency.",
    ),
    key(
        "when",
        "The condition where the dependency applies, such as `cfg(unix)`.",
    ),
    key(
        "cfg",
        "The cfgs that the dependency compiles with: `<name>`, or `<name>=\"<value>\"`. Its package declares each one in \
         its `[cfg]`. With `artifact`, they reach each crate of the program.",
    ),
    key(
        "files",
        "Each name and relative file or directory that the build script reads from the selected dependency.",
    ),
    key(
        "artifact",
        "The kinds of built files that the dependency supplies, such as `bin` or `cdylib:<crate>`, in place of its \
         library.",
    ),
    key(
        "target",
        "The target of the files of `artifact`: `host`, or a target name. The default is the target of the domain that gives \
         them, else that of the consumer.",
    ),
    key(
        "lib",
        "`true` also links the Rust library of a dependency with `artifact`.",
    ),
];
const CRATE: &[ManifestKey] = &[
    ManifestKey {
        values: &[
            "lib",
            "bin",
            "proc-macro",
            "cdylib",
            "staticlib",
            "test",
            "bench",
            "example",
            "build",
            "ui",
            "fuzz",
        ],
        ..key(
            "kind",
            "What rustc builds from the crate. A list names the library kinds that one compile builds from one root.",
        )
    },
    key(
        "crate-type",
        "The Rust output types of a library or an example, such as `rlib` and `dylib`. One compile writes each type.",
    ),
    key("path", "The root source file, relative to the package."),
    key(
        "edition",
        "The edition of the crate, in place of the edition of the package.",
    ),
    key(
        "deps",
        "The dependencies of this crate alone, by the name that its code uses.",
    ),
    key(
        "harness",
        "Whether a test or bench crate links the harness of libtest. The default is `true` for a test and `false` for \
         a bench.",
    ),
    key(
        "requires",
        "The features that the crate needs: `f` of the package, or `x/f` of its dependency `x`. The crate builds only \
         where they are on.",
    ),
    key("test", "Whether `sr test` runs the crate."),
    key("doctest", "Whether `sr test` runs the doctests of a library."),
    key("doc", "Whether `sr doc` documents the crate."),
    key(
        "fail",
        "The patterns of the compile-fail cases of a `ui` crate. A case must not compile, and its file \
         `<case>.stderr` holds its diagnostics.",
    ),
    key("pass", "The patterns of the cases of a `ui` crate that must compile."),
    key("when", "The `cfg(…)` condition where the cases of a `ui` crate exist."),
    key(
        "ignore",
        "The `cfg(…)` condition where `sr test` ignores the cases of a `ui` crate.",
    ),
    key("replaces", "The test of libtest that a `ui` crate replaces."),
];
/// The keys of an entry of `fail` or `pass` of a `ui` crate, as a table.
const CASE: &[ManifestKey] = &[
    key("path", "The pattern of the files of the cases."),
    key("when", "The `cfg(…)` condition where the cases exist."),
];
/// The keys of `replaces` of a `ui` crate.
const REPLACES: &[ManifestKey] = &[
    key("crate", "The crate that holds the test."),
    key("test", "The name of the test."),
];
pub(super) const LEVELS: &[&str] = &["allow", "warn", "deny", "forbid", "force-warn"];
/// The keys of a lint of `[lints]`, as a table.
const LINT: &[ManifestKey] = &[
    ManifestKey {
        values: LEVELS,
        ..key("level", "The level of the lint.")
    },
    key(
        "priority",
        "The order of the entry: a lower priority applies first. The default is 0.",
    ),
];
pub(super) const TOOLS: &[&str] = &["clippy", "rustdoc"];
pub(crate) const OPT_LEVEL: &[&str] = &["0", "1", "2", "3", "s", "z"];
/// The layouts of debug information that a Cargo profile can select.
pub(crate) const SPLIT_DEBUGINFO: &[&str] = &["off", "packed", "unpacked"];
/// The debug levels of rustc, from the least: `-C debuginfo` of `0`, `line-directives-only`, `line-tables-only`, `1`,
/// and `2`.
pub(crate) const DEBUG: &[&str] = &["none", "line-directives", "line-tables", "limited", "full"];
/// The stored word `off` means no cross-crate LTO. Explicit `lto = "off"` also disables local LTO.
pub(crate) const LTO: &[&str] = &["off", "disabled", "thin", "fat"];
pub(crate) const PANIC: &[&str] = &["unwind", "abort"];
pub(crate) const DUPLICATES: &[&str] = &["deny-public", "deny", "warn"];
/// The values of `[policy] required`, in the order that `sr ci` runs them.
pub(crate) const REQUIRED: &[&str] = &[
    "check",
    "test",
    "fuzz",
    "features",
    "targets",
    "msrv",
    "doc",
    "fmt",
    "supply-chain",
];
pub(super) const FEATURE_MODES: &[&str] = &["none", "default", "each", "all"];
/// The name of the package table of a profile that gives each unit of each third-party package its settings, in both
/// roles, before the table of its own package. It is `package."*"` of Cargo.
pub(crate) const THIRD_PARTY: &str = "*";
pub(crate) const BUILTIN_PROFILES: &[&str] = &[
    "dev",
    "release",
    "dist",
    "test",
    "bench",
    "profiling",
    "coverage",
    "fuzz",
];
/// The keys of `[profile.<name>]`. The keys after `panic` are those of the class tables, `deps` and `host`, and of each
/// table of `packages`.
const PROFILE: &[ManifestKey] = &[
    key(
        "inherits",
        "The profile that a custom profile starts from. A built-in profile takes none.",
    ),
    key("deps", "The settings of each unit of a dependency for the target."),
    key(
        "host",
        "The settings of each unit for the host: build scripts, proc macros, and their dependencies.",
    ),
    key(
        "packages",
        "The settings of each unit of one package, by its name. `\"*\"` takes each third-party package.",
    ),
    key(
        "cfg",
        "The cfgs that each crate of the target compiles with: `<name>`, or `<name>=\"<value>\"`. The conditions of \
         dependencies read them too. A profile keeps those of the profile that it inherits.",
    ),
    key(
        "lto",
        "Use `\"off\"` to disable all link-time optimization. With `false`, rustc can optimize within each crate. \
         Use `\"thin\"` or `\"fat\"` for optimization across crates.",
    ),
    ManifestKey {
        values: PANIC,
        ..key("panic", "What a panic does. It applies to each unit of a target.")
    },
    key(
        "opt-level",
        "The optimization level of rustc: 0 to 3, `\"s\"` for a small file, or `\"z\"` for the smallest file.",
    ),
    ManifestKey {
        values: DEBUG,
        ..key(
            "debug",
            "How much debug information rustc writes. `limited` keeps line tables and functions, but no types or \
             variables.",
        )
    },
    ManifestKey {
        values: SPLIT_DEBUGINFO,
        ..key(
            "split-debuginfo",
            "The debug layout to use when rustc supports it for the target.",
        )
    },
    key(
        "codegen-units",
        "The most codegen units of rustc for each crate: a whole number above 0.",
    ),
    key("strip", "Whether the linker removes the symbols of each final file."),
    key("overflow-checks", "Whether an integer overflow panics."),
    key(
        "debug-assertions",
        "Whether `debug_assert!` and `cfg(debug_assertions)` are on.",
    ),
    key("frame-pointers", "Whether rustc keeps the frame pointers."),
    key(
        "rustflags",
        "More rustc flags, in order. A flag with a key of its own is an error (SR1015).",
    ),
];
/// The keys of `[profile.<name>.deps]`, `[profile.<name>.host]`, and `[profile.<name>.packages.<package>]`. `cfg`, `lto`,
/// and `panic` apply to each unit of a target.
const CLASS: &[ManifestKey] = PROFILE.split_at(7).1;
/// The keys of the root `[test]`.
const TEST: &[ManifestKey] = &[
    key(
        "timeout",
        "The seconds that one test can take. After them, subrosa stops its process, which then fails. A process of \
         several tests gets that time for each of them.",
    ),
    key(
        "slow",
        "The seconds after which subrosa reports one test as slow. A process of several tests gets that time for each \
         of them.",
    ),
    key(
        "retries",
        "How many times subrosa runs the failed tests of a test binary again. The default is 0.",
    ),
    key(
        "reuse",
        "Whether a pass that the store holds for the inputs of a test stands for its run. The default is `true`.",
    ),
    key(
        "unset-env",
        "A list of variables that tests do not inherit. For example, use `unset-env = [\"SSH_AUTH_SOCK\"]`. The build keeps its inputs. The project and runner can still set these variables.",
    ),
    key(
        "select",
        "The words of a run of tests whose command line has none. For example, `select = [\"!test:needs_a_lab\"]` leaves \
         out each test of that name. `sr test 'test:*'` runs each test.",
    ),
    key("groups", "Each group of tests, by name, with its settings."),
];
/// The keys of a group of the root `[test]`.
const GROUP: &[ManifestKey] = &[
    key("tests", "The selectors of the tests that the group takes."),
    key(
        "fixtures",
        "Runtime programs for whole test binaries. Give each as `NAME=PACKAGE/BIN`.",
    ),
    key("threads", "The most tests of the group that run at once."),
    key(
        "cores",
        "The job tokens of one test of the group: a count above 0, or `\"all\"`.",
    ),
    key("timeout", "The `timeout` of `[test]`, for the tests of the group."),
    key("slow", "The `slow` of `[test]`, for the tests of the group."),
    key("retries", "The `retries` of `[test]`, for the tests of the group."),
    ManifestKey {
        values: &["each", "shared"],
        ..key(
            "process",
            "How the tests of each libtest binary of the group run. `each`, the default, gives each test a process. \
             `shared` runs them in one process, as `cargo test` does.",
        )
    },
];
const POLICY: &[ManifestKey] = &[
    ManifestKey {
        values: DUPLICATES,
        ..key(
            "duplicates",
            "What two or more buckets of one package do. `deny-public` fails a duplicate behind a public edge, and \
             warns of each other one.",
        )
    },
    ManifestKey {
        values: REQUIRED,
        ..key(
            "required",
            "The checks that `sr ci` runs, in the order of the values below. `check` takes each crate of each member. \
             `features` takes the sets of `features`, and `targets` checks each target of `[toolchain] targets`.",
        )
    },
    key(
        "unify-exempt",
        "Names third-party packages that take features from the selected packages. Use `[\"*\"]` for all dependencies. Other dependencies take features from the domain.",
    ),
    key(
        "min-publish-age",
        "How old a version must be before a resolve takes it: `\"0\"`, or a count and `minutes`, `hours`, `days`, or \
         `weeks`. The default is 7 days.",
    ),
    key("allow", "The exceptions to each rule, each with its reason."),
    key(
        "supply-chain",
        "The snapshot, licenses, sources, package rules, and dated exceptions for the supply-chain check.",
    ),
    ManifestKey {
        values: FEATURE_MODES,
        ..key(
            "features",
            "The feature sets that `sr ci` checks for this package, and `sr package` with the lowest permitted versions: \
             a mode, or a list. An entry of the list is a feature, a mode such as `mode:default`, or an array of features \
             that one check turns on together.",
        )
    },
    ManifestKey {
        values: FEATURE_MODES,
        ..key(
            "test-features",
            "More feature sets in which `sr ci` runs the tests of this package, in the form of `features`. The `test` check always runs them with the default features.",
        )
    },
    key(
        "targets",
        "The feature sets that the `targets` check of `sr ci` takes for this package, by target, in the form of \
         `features`. The key `*` is each other target, and a target with no entry takes the default features.",
    ),
];
/// The keys of `[policy]` that hold for the package of their manifest alone, so a member can have them too.
pub(crate) const PACKAGE_POLICY: [&str; 3] = ["features", "test-features", "targets"];
/// The rules of `[policy.allow]`. The invariant of unused dependencies reads `unused-dependencies`.
const RULES: &[ManifestKey] = &[
    key("duplicates", "Each duplicate that the policy allows."),
    key(
        "publish-age",
        "Each package or registry that `min-publish-age` does not hold back.",
    ),
    key(
        "publisher",
        "Each package or registry whose versions a weaker publisher does not hold back. A weaker publisher is a token \
         after a trusted publish, or another repository.",
    ),
    key(
        "unused-dependencies",
        "The dependency entries of a package that the check of unused dependencies keeps.",
    ),
];
/// The names of the rules of `[policy.allow]`.
pub(super) const ALLOW: &[&str] = &[RULES[0].name, RULES[1].name, RULES[2].name, RULES[3].name];
const REASON: ManifestKey = key("reason", "Why the entry holds.");
const EXPIRES: ManifestKey = key(
    "expires",
    "The date, such as `2026-11-01`, from which the entry holds no more.",
);
const SCOPE_PACKAGE: ManifestKey = key("package", "The package that the entry covers.");
const SCOPE_REGISTRY: ManifestKey = key("registry", "The registry that the entry covers.");
/// The keys of an entry of each rule of `[policy.allow]`. The entry of `unused-dependencies` lasts until it allows
/// nothing, so it takes no `expires`.
const ALLOW_KEYS: [&[ManifestKey]; 4] = [
    &[
        SCOPE_PACKAGE,
        key("buckets", "The buckets of the duplicate, such as `1` and `0.9`."),
        REASON,
        EXPIRES,
    ],
    &[SCOPE_PACKAGE, SCOPE_REGISTRY, REASON, EXPIRES],
    &[SCOPE_PACKAGE, SCOPE_REGISTRY, REASON, EXPIRES],
    &[
        SCOPE_PACKAGE,
        key(
            "aliases",
            "The name of each dependency entry of the package that the check keeps.",
        ),
        REASON,
    ],
];
/// The keys of an entry of `[domains]`.
const DOMAIN: &[ManifestKey] = &[
    key(
        "root",
        "The directory of an independent workspace. Its path dependencies resolve in this domain.",
    ),
    key(
        "toolchain",
        "The compiler of the domain: a release, as `channel` of `[toolchain]` names one, which the lock of the domain pins, or \
         a custom toolchain of `[toolchains]`. The default is the compiler of the project. Only a file crosses two \
         compilers, such as a program (`SR4033`).",
    ),
    key(
        "target",
        "The target of each member of the domain, in each command, such as `bpfel-unknown-none`. The default is the target \
         of the command.",
    ),
    key(
        "profile",
        "The profile of each program of the domain, with each crate that it links, in each command. The default is the \
         profile of the command.",
    ),
    key(
        "members",
        "The members of the domain, as patterns over the members of the workspace.",
    ),
    key(
        "deps",
        "The shared requirement of each dependency of the domain, by name.",
    ),
];
/// The keys of an entry of `[target]`.
const TARGET: &[ManifestKey] = &[
    key(
        "linker",
        "The linker for rustc and doctests. A relative path starts at the workspace root. A program name uses PATH.",
    ),
    key(
        "rustflags",
        "The rustc flags of each unit whose target holds the condition, after the flags of the profile.",
    ),
    key(
        "runner",
        "The program that starts each test of the target, and then its arguments. A relative path starts at the \
         workspace root. A program name uses PATH.",
    ),
    key(
        "toolchain",
        "The custom toolchain of `[toolchains]` that compiles each crate for the target, such as `sbpfv3-solana-solana`. \
         The versions stay those of the lock of the package. The entry names the triple of the target.",
    ),
    key(
        "profile",
        "The profile of each crate for the target, in each command. The default is that of the lock domain, else that of \
         the command. The entry names the triple of the target.",
    ),
];
/// The keys of `[format]`.
const FORMAT: &[ManifestKey] = &[key(
    "engine",
    "`native`, the formatter of subrosa, or `rustfmt`, the rustfmt of the toolchain. The default is `native`.",
)];
/// The values of `[format] engine`.
const ENGINES: &[&str] = &["native", "rustfmt"];
/// The keys of `[toolchain]`.
const TOOLCHAIN: &[ManifestKey] = &[
    key(
        "channel",
        "A release such as `1.92`, `stable`, `beta`, `nightly`, or `nightly-YYYY-MM-DD`. The default is the newest \
         stable release at or above `rust-version`.",
    ),
    key(
        "nightly",
        "The nightly toolchain of a build with a sanitizer, such as `sr fuzz`: `nightly` or `nightly-YYYY-MM-DD`. A \
         nightly `channel` takes its place.",
    ),
    key(
        "targets",
        "Each target of the project. A list closes the target set of the resolution.",
    ),
    key(
        "std",
        "Each target whose standard library the toolchain holds, beside the targets of a build. It changes no \
         resolution.",
    ),
    key(
        "components",
        "Each component that the toolchain holds, such as `rust-src`.",
    ),
];
/// The keys of `[toolchains.<name>]`.
const CUSTOM: &[ManifestKey] = &[
    key(
        "release",
        "The Rust release of its `rustc`, such as `1.97.0`. It bounds the `rust-version` of each dependency of the domain.",
    ),
    key(
        "archives",
        "The archive of the toolchain for each host, by the triple of the host.",
    ),
];
/// The keys of `[toolchains.<name>.archives.<host>]`.
const ARCHIVE: &[ManifestKey] = &[
    key(
        "url",
        "The URL of a `.tar.gz` or `.tar.bz2` archive of at most 1 GiB. It must contain `bin/rustc` at the top or in one directory.",
    ),
    key(
        "sha256",
        "The SHA-256 of the archive, as 64 lowercase hex digits. subrosa runs no compiler from an archive with another one.",
    ),
];
/// The keys of an entry of `[env]`, as a table.
const ENV: &[ManifestKey] = &[
    key(
        "path",
        "A path relative to the workspace root. Use `.` for the root. An empty path keeps the final separator.",
    ),
    key(
        "git",
        "`\"revision\"`: the commit of `HEAD` of the checkout. Only a compile gets it, and a commit compiles again only \
         the crates that read it.",
    ),
];
/// The keys of `[vendor]`.
const VENDOR: &[ManifestKey] = &[key(
    "dir",
    "The directory below the root that holds the sources of each lock.",
)];
/// The keys of an entry of `[registries]`.
const REGISTRY: &[ManifestKey] = &[key("index", "The URL of the sparse index of the registry.")];
/// Each key table of `subrosa.toml` below `TOP`, with the heading of its section, in the order of the reference page of
/// the keys.
pub(crate) const TABLES: &[(&str, &[ManifestKey])] = &[
    ("`[package]`", PACKAGE),
    ("`[workspace]`", WORKSPACE),
    ("An entry of `[workspace.deps]` or of the `deps` of a domain", SHARED),
    ("`[domains.<name>]`", DOMAIN),
    (
        "An entry of `[deps]`, `[test-deps]`, `[build-deps]`, or the `deps` of a crate",
        DEP,
    ),
    ("`[crates.<name>]`", CRATE),
    ("An entry of `fail` or `pass` of a `ui` crate", CASE),
    ("`replaces` of a `ui` crate", REPLACES),
    ("A lint of `[lints]`", LINT),
    ("`[profile.<name>]`", PROFILE),
    (
        "`[profile.<name>.deps]`, `[profile.<name>.host]`, and `[profile.<name>.packages.<package>]`",
        CLASS,
    ),
    ("`[target.\"<platform>\"]`", TARGET),
    ("An entry of `[tools]`", TOOL_REQUIREMENT),
    ("An entry of `[tasks]`", TASK),
    ("`[toolchain]`", TOOLCHAIN),
    ("`[toolchains.<name>]`", CUSTOM),
    ("`[toolchains.<name>.archives.<host>]`", ARCHIVE),
    ("`[format]`", FORMAT),
    ("`[patch.<name>]`", PATCH),
    ("`[registries.<name>]`", REGISTRY),
    ("`[vendor]`", VENDOR),
    ("An entry of `[env]`", ENV),
    ("`[policy]`", POLICY),
    ("`[policy.supply-chain]`", super::supply::KEYS),
    ("`[policy.supply-chain.snapshot]`", super::supply::SNAPSHOT),
    ("`[[policy.supply-chain.deny]]`", super::supply::DENY),
    ("`[[policy.supply-chain.features]]`", super::supply::FEATURES),
    ("`[[policy.supply-chain.exceptions]]`", super::supply::EXCEPTIONS),
    ("`[[policy.supply-chain.clarify]]`", super::supply::CLARIFY),
    ("`[[policy.supply-chain.skip-duplicates]]`", super::supply::SKIP),
    ("`[policy.allow]`", RULES),
    ("`[[policy.allow.duplicates]]`", ALLOW_KEYS[0]),
    ("`[[policy.allow.publish-age]]`", ALLOW_KEYS[1]),
    ("`[[policy.allow.publisher]]`", ALLOW_KEYS[2]),
    ("`[[policy.allow.unused-dependencies]]`", ALLOW_KEYS[3]),
    ("`[test]`", TEST),
    ("`[test.groups.<name>]`", GROUP),
];

/// Checks and lowers one manifest read in `role`. `file` is its path relative
/// to the root.
///
/// # Errors
///
/// Every rule the file breaks, each with a span.
pub(super) fn lower(
    document: &Document<'_>,
    role: Role,
    file: &str,
    text: &str,
    names: &mut Interner,
) -> Result<Draft, Vec<Diagnostic>> {
    let mut cx = Cx {
        read: Reader {
            document,
            file,
            text,
            errors: Vec::new(),
        },
        dir: Path::new(file).parent().unwrap_or_else(|| Path::new("")),
        role,
        names,
        whens: Vec::new(),
        cases: Vec::new(),
    };
    if let Some(newer) = cx.newer() {
        return Err(vec![newer]);
    }
    let draft = cx.manifest();
    if cx.read.errors.is_empty() {
        Ok(draft)
    } else {
        Err(cx.read.errors)
    }
}

/// Lowering state: the manifest being read, and the engine's names.
struct Cx<'d, 'a> {
    read: Reader<'d, 'a>,
    /// The directory of the manifest, relative to the root.
    dir: &'d Path,
    role: Role,
    names: &'d mut Interner,
    /// Each `cfg(…)` of a `when`, with its span: its names are checked once the `[cfg]` of the package is known.
    whens: Vec<(Predicate, Span)>,
    /// Each `cfg(…)` of a `when` or an `ignore` of a `ui` crate, with its span, checked as those of `whens` are.
    cases: Vec<(Predicate, Span)>,
}

type FeatureGroup = (Sym, Vec<(String, Span)>);

/// What a package's tables lower into, gathered before `[package]` is known.
#[derive(Default)]
struct Parts {
    uses: Vec<Use>,
    features: Vec<Feature>,
    feature_groups: Vec<FeatureGroup>,
    cfgs: Vec<Cfg>,
    crates: Vec<CrateDecl>,
    lints: Vec<Lint>,
    apart: bool,
    feature_policy: Option<FeaturePolicy>,
    test_policy: Option<FeaturePolicy>,
    target_policy: Vec<(String, FeaturePolicy)>,
    /// Every `dep:x` and `x/f` entry, checked against `uses` once all are known.
    refs: Vec<Ref>,
    /// Each feature that a list of `[policy]` names, with its key, checked against `features`.
    policy_features: Vec<(&'static str, (String, Span))>,
    /// The first package-only table, for the error when there is no package.
    first: Option<Span>,
}

/// One `[features]` entry as written.
struct FeatureDecl {
    name: String,
    items: Vec<(String, Span)>,
}

/// A feature entry that names a dependency. `dep:x` enables it. `x/f` requests
/// its feature `f` and never enables it.
#[derive(Debug)]
pub(super) struct Ref {
    pub(super) name: String,
    /// `f` for `x/f`. `None` for `dep:x`.
    pub(super) feature: Option<String>,
    pub(super) span: Span,
}

impl<'d, 'a> Cx<'d, 'a> {
    /// The symbol of `text`. A refusal of the names is an error of the read (SR0013), and gives `None`.
    fn sym(&mut self, text: &str) -> Option<Sym> {
        (self.names.intern_str(text))
            .map_err(|error| self.read.push(exceeded(error)))
            .ok()
    }

    /// The symbols of `items`, as [`Cx::sym`] gives them.
    fn syms(&mut self, items: &[(String, Span)]) -> Option<Vec<Sym>> {
        syms(self.names, items)
            .map_err(|error| self.read.push(exceeded(error)))
            .ok()
    }

    /// SR1024 for a root `subrosa-version` that names a newer subrosa than this one. It comes before the strict
    /// parse, so a key of a newer subrosa gives the version that it needs, not an unknown key.
    fn newer(&self) -> Option<Diagnostic> {
        if self.role == Role::Member {
            return None;
        }
        let node = self.read.document.get(self.read.document.root(), "subrosa-version")?;
        let Value::String(text) = &node.value else {
            return None;
        };
        let (needed, this) = (crate::resolve::release(text)?, Version::parse(crate::VERSION).ok()?);
        (needed > this).then(|| {
            let message = format!(
                "`{}` requires subrosa {needed}, and this is subrosa {this}",
                self.read.file
            );
            (self.read.error("SR1024", node.span, message, "a newer subrosa"))
                .help(format!("install subrosa {needed} or newer"))
        })
    }

    /// `subrosa-version`: the oldest release of subrosa that reads the project, such as `"0.2"`.
    fn subrosa_version(&mut self, node: &'d Node<'a>) {
        if let Some(text) = self.read.string(node, "subrosa-version")
            && crate::resolve::release(text).is_none()
        {
            let message = format!("`subrosa-version` is a release of subrosa such as \"0.2\", found `{text}`");
            self.read
                .push(self.read.error("SR1003", node.span, message, "invalid release"));
        }
    }

    fn manifest(&mut self) -> Draft {
        let mut draft = Draft {
            role: self.role,
            ..Draft::default()
        };
        let mut parts = Parts::default();
        let mut package = None;
        let mut domains = Vec::new();
        for (key, node) in self.entries(self.read.document.root(), TOP, "the manifest") {
            let name = &*key.name;
            if ROOT_ONLY.contains(&name) && self.role == Role::Member {
                let message = match node.value {
                    Value::Table(_) => format!("`[{name}]` is only allowed in the root manifest"),
                    _ => format!("`{name}` is only allowed in the root manifest"),
                };
                self.read
                    .push(self.read.error("SR1002", key.span, message, "not allowed in a member"));
                continue;
            }
            match name {
                "subrosa-version" => self.subrosa_version(node),
                "default-target" => draft.settings.default_target = self.target_of(node, name),
                "package" => package = self.read.table(node, "package").map(|table| (table, node.span)),
                "workspace" => draft.workspace = self.workspace(node, &mut draft.requirements, &mut draft.settings),
                "domains" => domains = self.domains(key, node),
                "deps" | "test-deps" | "build-deps" => {
                    let class = match name {
                        "deps" => DepClass::Normal,
                        "test-deps" => DepClass::Test,
                        _ => DepClass::Build,
                    };
                    parts.first.get_or_insert(key.span);
                    if let Some(table) = self.read.table(node, name) {
                        self.deps(table, class, None, &mut parts.uses);
                    }
                }
                "features" => {
                    parts.first.get_or_insert(key.span);
                    parts.features = self.features(node, &mut parts.refs);
                }
                "feature-groups" => {
                    parts.first.get_or_insert(key.span);
                    parts.feature_groups = self.feature_groups(node);
                }
                "cfg" => {
                    parts.first.get_or_insert(key.span);
                    parts.cfgs = self.cfgs(node);
                }
                "crates" => {
                    parts.first.get_or_insert(key.span);
                    self.crates(node, &mut parts);
                }
                "lints" => {
                    let (lints, clippy, apart) = self.lints(node);
                    if self.role == Role::Member {
                        (parts.lints, parts.apart) = (lints, apart);
                    } else {
                        draft.settings.lints = lints;
                        draft.settings.clippy = clippy;
                    }
                }
                "profile" => draft.settings.profiles = self.profiles(node),
                "target" => draft.settings.targets = self.targets(node),
                "toolchain" => draft.settings.toolchain = self.toolchain(node),
                "toolchains" => draft.settings.toolchains = self.toolchains(node),
                "patch" => draft.settings.patches = self.patches(node),
                "registries" => draft.settings.registries = self.registries(node),
                "vendor" => draft.settings.vendor = self.vendor(node),
                "env" => draft.settings.env = self.env(node),
                "test" => draft.test = self.test(node),
                "format" => draft.rustfmt = self.format(node),
                "tools" => draft.tools = self.tools(node),
                "tasks" => draft.settings.generators = self.generators(node),
                _ => self.policy(node, &mut draft.settings, &mut parts),
            }
        }
        if let Some(workspace) = &mut draft.workspace {
            workspace.domains = domains;
        }
        match package {
            Some((table, span)) => draft.package = self.package(table, span, parts),
            None if self.role != Role::Workspace => {
                let message = "a member or lone manifest needs `[package]`".to_owned();
                self.read.push(
                    self.read
                        .error("SR1004", Span::default(), message, "no `[package]` in this file"),
                );
            }
            None => {
                if let Some(span) = parts.first {
                    let message = "this table describes a package, but the manifest has no `[package]`".to_owned();
                    self.read
                        .push(self.read.error("SR1002", span, message, "needs `[package]`"));
                }
            }
        }
        draft
    }

    fn package(&mut self, table: &'d Table<'a>, span: Span, parts: Parts) -> Option<PackageDraft> {
        let mut name = None;
        let mut fields = Fields::default();
        let mut links = None;
        let mut default_run = None;
        let mut discover = None;
        let mut cargo_tests = false;
        for (key, node) in self.entries(table, PACKAGE, "[package]") {
            match &*key.name {
                "name" => {
                    name = self
                        .read
                        .string(node, "name")
                        .filter(|&text| self.read.name(text, node.span))
                }
                "links" => links = self.read.string(node, "links").and_then(|text| self.sym(text)),
                "default-run" => {
                    default_run =
                        (self.read.string(node, "default-run")).and_then(|text| Some((self.sym(text)?, node.span)));
                }
                "discover" => discover = Some(self.discover(node)),
                "test-layout" => cargo_tests = self.read.choice(node, "test-layout", &["cargo"]).is_some(),
                _ => self.field(key, node, &mut fields),
            }
        }
        let Some(name) = name else {
            if self.read.document.get(table, "name").is_none() {
                self.read.push(
                    self.read
                        .error("SR1004", span, "`[package]` has no `name`".to_owned(), "needs `name`"),
                );
            }
            return None;
        };
        self.references(&parts);
        self.conditions(&parts);
        let mut feature_groups = Vec::with_capacity(parts.feature_groups.len());
        for (group, features) in parts.feature_groups {
            feature_groups.push((group, self.syms(&features)?));
        }
        Some(PackageDraft {
            name: name.to_owned(),
            span,
            fields,
            links,
            default_run,
            discover,
            cargo_tests,
            uses: parts.uses,
            features: parts.features,
            feature_groups,
            cfgs: parts.cfgs,
            crates: parts.crates,
            lints: parts.lints,
            apart: parts.apart,
            feature_policy: parts.feature_policy,
            test_policy: parts.test_policy,
            target_policy: parts.target_policy,
            refs: parts.refs,
        })
    }

    /// `dep:x` activates an optional dependency. `x/f` requests a feature only where the dependency applies.
    fn references(&mut self, parts: &Parts) {
        for reference in &parts.refs {
            let (name, span) = (reference.name.as_str(), reference.span);
            let error = if !parts.uses.iter().any(|dep| dep.name == name) {
                let message = format!("no dependency of this package is named `{name}`");
                let error = self.read.error("SR1013", span, message, "no such dependency");
                match closest(name, parts.uses.iter().map(|dep| dep.name.as_str())) {
                    Some(close) => error.help(format!("did you mean `{close}`?")),
                    None => error,
                }
            } else if reference.feature.is_none() && !parts.uses.iter().any(|dep| dep.name == name && dep.spec.optional)
            {
                let message = format!("`{name}` is not optional, so `dep:{name}` cannot enable it");
                let error = self.read.error("SR1013", span, message, "not optional");
                if parts
                    .uses
                    .iter()
                    .any(|dep| dep.name == name && dep.class != DepClass::Test)
                {
                    error.help(format!("mark `{name}` `optional = true`, or remove `dep:{name}`"))
                } else {
                    error.help(format!("remove `dep:{name}` because tests already include `{name}`"))
                }
            } else {
                continue;
            };
            self.read.push(error);
        }
        for dep in parts
            .uses
            .iter()
            .filter(|dep| dep.spec.optional && dep.class != DepClass::Test)
        {
            if !parts
                .refs
                .iter()
                .any(|reference| reference.feature.is_none() && reference.name == dep.name)
            {
                let message = format!("`{}` is optional, but no feature enables it", dep.name);
                self.read.push(
                    self.read
                        .error("SR1013", dep.span, message, "never enabled")
                        .help(format!("add `\"dep:{}\"` to a feature, or remove `optional`", dep.name)),
                );
            }
        }
        let features: FastSet<Sym> = parts.features.iter().map(|feature| feature.name).collect();
        let declared =
            |names: &Interner, name: &str| names.get(name.as_bytes()).is_some_and(|sym| features.contains(&sym));
        for (key, (name, span)) in &parts.policy_features {
            if !declared(self.names, name) {
                let message = format!("`[policy] {key}` names `{name}`, which is not a feature of this package");
                self.read
                    .push(self.read.error("SR1013", *span, message, "no such feature"));
            }
        }
        let mut grouped = FastMap::default();
        for (group, members) in &parts.feature_groups {
            for (name, span) in members {
                if !declared(self.names, name) {
                    let message = format!(
                        "feature group `{}` names `{name}`, which is not a feature of this package",
                        self.names.text(*group)
                    );
                    self.read
                        .push(self.read.error("SR1013", *span, message, "no such feature"));
                }
                if let Some(previous) = grouped.insert(name.as_str(), *group)
                    && previous != *group
                {
                    let message = format!(
                        "feature `{name}` belongs to both `{}` and `{}`",
                        self.names.text(previous),
                        self.names.text(*group)
                    );
                    self.read.push(
                        self.read
                            .error("SR1013", *span, message, "feature groups must be disjoint"),
                    );
                }
            }
        }
        for decl in &parts.crates {
            for (name, span) in &decl.requires {
                let (known, why) = match name.split_once('/') {
                    Some((wanted, _)) => (parts.uses.iter().any(|dep| dep.name == wanted), "names no dependency"),
                    None => (declared(self.names, name), "is not a feature"),
                };
                if !known {
                    let message = format!("crate `{}` requires `{name}`, which {why} of this package", decl.name());
                    self.read
                        .push(self.read.error("SR1013", *span, message, "no such feature"));
                }
            }
        }
    }

    /// One `[package]` key a workspace may also default.
    fn field(&mut self, key: &Key<'_>, node: &'d Node<'a>, fields: &mut Fields) {
        match &*key.name {
            "version" => {
                fields.version = self
                    .read
                    .string(node, "version")
                    .and_then(|text| self.read.version(text, node.span))
            }
            "publish" => {
                use super::cargo::Publish;
                fields.publish = super::cargo::Field::Own(match node.value {
                    Value::Boolean(true) => Publish::On,
                    Value::Boolean(false) => Publish::To(Vec::new()),
                    _ => Publish::To(texts(self.read.names(node, "publish"))),
                });
            }
            "edition" => {
                fields.edition = self
                    .read
                    .choice(node, "edition", &Edition::ALL.map(Edition::as_str))
                    .and_then(Edition::parse);
            }
            "rust-version" => {
                fields.rust_version = self
                    .read
                    .string(node, "rust-version")
                    .filter(|&text| self.read.release("rust-version", text, node.span))
                    .map(str::to_owned)
            }
            "license" => fields.license = self.read.string(node, "license").map(str::to_owned),
            "description" => fields.description = self.read.string(node, "description").map(str::to_owned),
            "repository" => fields.repository = self.read.string(node, "repository").map(str::to_owned),
            "homepage" => fields.homepage = self.read.string(node, "homepage").map(str::to_owned),
            "documentation" => fields.documentation = self.read.string(node, "documentation").map(str::to_owned),
            "keywords" => fields.keywords = self.read.listing(node, "keywords"),
            "categories" => fields.categories = self.read.listing(node, "categories"),
            "include" => fields.include = self.read.patterns(node, "include"),
            "exclude" => fields.exclude = self.read.patterns(node, "exclude"),
            "readme" => {
                fields.readme = match &node.value {
                    Value::Boolean(false) => Some(None),
                    Value::String(path) => Some(Some(path.to_string())),
                    other => self.read.mismatch(node, "readme", "a path or `false`", other),
                }
            }
            "license-file" => fields.license_file = self.read.string(node, "license-file").map(str::to_owned),
            _ => {
                fields.metadata = self
                    .read
                    .table(node, "metadata")
                    .map(|_| read::json(self.read.document, node))
            }
        }
    }

    fn workspace(
        &mut self,
        node: &'d Node<'a>,
        requirements: &mut Vec<Requirement>,
        settings: &mut Settings,
    ) -> Option<WorkspaceDraft> {
        let table = self.read.table(node, "workspace")?;
        let mut workspace = WorkspaceDraft::default();
        for (key, node) in self.entries(table, WORKSPACE, "[workspace]") {
            match &*key.name {
                "members" => workspace.members = self.patterns(node, true),
                "default-members" => settings.default_members = Some(texts(self.read.names(node, "default-members"))),
                "deps" => {
                    if let Some(table) = self.read.table(node, "deps") {
                        *requirements = self.requirements(table);
                    }
                }
                "metadata" => {
                    workspace.metadata =
                        (self.read.table(node, "metadata")).map(|_| read::json(self.read.document, node));
                }
                _ => self.field(key, node, &mut workspace.defaults),
            }
        }
        Some(workspace)
    }

    fn domains(&mut self, key: &Key<'_>, node: &'d Node<'a>) -> Vec<DomainDraft> {
        let mut domains = Vec::new();
        if self.role != Role::Workspace {
            let message = "`[domains]` needs a `[workspace]`".to_owned();
            self.read
                .push(self.read.error("SR1002", key.span, message, "not in a workspace root"));
            return domains;
        }
        let Some(table) = self.read.table(node, "domains") else {
            return domains;
        };
        for (key, node) in self.read.document.entries(table) {
            if key.name == "default" {
                let message = "`default` is the workspace's own domain".to_owned();
                self.read
                    .push(self.read.error("SR1005", key.span, message, "reserved name"));
                continue;
            }
            if !self.read.name(&key.name, key.span) {
                continue;
            }
            let Some(domain) = self.read.table(node, "domain") else {
                continue;
            };
            let mut members = Vec::new();
            let mut requirements = Vec::new();
            let (mut root, mut toolchain, mut target, mut profile) = (None, None, None, None);
            for (field, node) in self.entries(domain, DOMAIN, "[domains]") {
                if &*field.name == "root" {
                    root = self.read.string(node, "root").map(str::to_owned);
                } else if &*field.name == "toolchain" {
                    toolchain = (self.read.string(node, "toolchain"))
                        .filter(|&text| self.declares("toolchains", text) || self.channel(text, node.span))
                        .map(str::to_owned);
                } else if &*field.name == "target" {
                    target = self.target_of(node, "target");
                } else if &*field.name == "profile" {
                    profile = self.profile_of(node);
                } else if &*field.name == "members" {
                    members = self.patterns(node, false);
                } else if let Some(table) = self.read.table(node, "deps") {
                    requirements = self.requirements(table);
                }
            }
            domains.push(DomainDraft {
                root,
                toolchain,
                target,
                profile,
                name: key.name.to_string(),
                members,
                requirements,
            });
        }
        domains
    }

    /// The `profile` of a lock domain or of a `[target]` entry. SR1003 for a profile that does not exist.
    fn profile_of(&mut self, node: &'d Node<'a>) -> Option<String> {
        let name = self.read.string(node, "profile")?;
        if BUILTIN_PROFILES.contains(&name) || self.declares("profile", name) {
            return Some(name.to_owned());
        }
        let message = format!("profile `{name}` does not exist");
        self.read.push(self.read.error("SR1003", node.span, message, "profile"));
        None
    }

    /// A shared requirements table: `[workspace.deps]` or a domain's `deps`. An entry can also hold `features` and
    /// `default-features`, which each use takes.
    fn requirements(&mut self, table: &'d Table<'a>) -> Vec<Requirement> {
        let mut requirements = Vec::new();
        for (key, node) in self.read.document.entries(table) {
            if self.read.name(&key.name, key.span)
                && let Some(requirement) = self.requirement(&key.name, node, SHARED)
            {
                let (mut features, mut default_features) = (Vec::new(), None);
                if let Value::Table(table) = &node.value {
                    for (key, value) in self.read.document.entries(table) {
                        match &*key.name {
                            "features" => {
                                let names = self.read.feature_names(value, "features");
                                features = self.syms(&names).unwrap_or_default();
                            }
                            "default-features" => default_features = self.read.boolean(value, "default-features"),
                            _ => {}
                        }
                    }
                }
                requirements.push(Requirement {
                    shared: true,
                    features,
                    default_features,
                    ..requirement
                });
            }
        }
        requirements
    }

    fn generators(&mut self, node: &'d Node<'a>) -> Vec<super::Generator> {
        let Some(table) = self.read.table(node, "tasks") else {
            return Vec::new();
        };
        let mut tasks = Vec::new();
        for (name, node) in self.read.document.entries(table) {
            let Some(fields) = self.read.table(node, "task") else {
                continue;
            };
            let mut task = super::Generator {
                name: name.name.to_string(),
                run: Vec::new(),
                outputs: Vec::new(),
            };
            for (field, value) in self.entries(fields, TASK, "an entry of `[tasks]`") {
                let list = texts(self.read.strings(value, &field.name).unwrap_or_default());
                match &*field.name {
                    "run" => task.run = list,
                    _ => task.outputs = list,
                }
            }
            match task.check() {
                Ok(()) => tasks.push(task),
                Err(message) => self
                    .read
                    .push(self.read.error("SR1003", node.span, message, "invalid generator")),
            }
        }
        tasks
    }

    /// Reads the source of each project tool. A registry tool can take its version from a locked library.
    fn tools(&mut self, node: &'d Node<'a>) -> Vec<(Requirement, Option<Sym>, Option<Sym>)> {
        let Some(table) = self.read.table(node, "tools") else {
            return Vec::new();
        };
        let mut tools = Vec::new();
        for (key, node) in self.read.document.entries(table) {
            if !self.read.name(&key.name, key.span) {
                continue;
            }
            let mut choice = |field| {
                let Value::Table(table) = &node.value else { return None };
                let entry = self.read.document.get(table, field)?;
                let name = self.read.string(entry, field)?;
                let valid = if field == "bin" {
                    self.read.crate_name(name, false, entry.span)
                } else {
                    self.read.name(name, entry.span)
                };
                valid.then(|| self.sym(name)).flatten()
            };
            let library = choice("version-from");
            let binary = choice("bin");
            if let Some(requirement) = self.requirement(&key.name, node, TOOL_REQUIREMENT) {
                tools.push((requirement, library, binary));
            }
        }
        tools
    }

    /// A requirement entry. A table can also hold the keys in `allowed` that
    /// are not requirement keys (the use keys of a dependency).
    fn requirement(&mut self, name: &str, node: &'d Node<'a>, allowed: &[ManifestKey]) -> Option<Requirement> {
        match &node.value {
            Value::String(text) => self.read.requirement_text(text, node.span).and_then(|version| {
                Some(Requirement {
                    name: self.sym(name)?,
                    version: Some(version),
                    source: Source::Registry("crates-io".into()),
                    shared: false,
                    features: Vec::new(),
                    default_features: None,
                })
            }),
            Value::Table(table) => {
                let mut version = None;
                let mut registry_name = None;
                let mut git = None;
                let mut reference = Vec::new();
                let mut path = None;
                let mut package = None;
                for (key, value) in self.entries(table, allowed, &format!("dependency `{name}`")) {
                    match &*key.name {
                        "version" => {
                            version = self
                                .read
                                .string(value, "version")
                                .and_then(|text| self.read.requirement_text(text, value.span))
                        }
                        "registry" => {
                            registry_name = self
                                .read
                                .string(value, "registry")
                                .filter(|&text| self.read.name(text, value.span))
                        }
                        "git" => git = self.read.string(value, "git"),
                        "rev" | "tag" | "branch" => {
                            if let Some(text) = self.read.string(value, &key.name) {
                                reference.push(match &*key.name {
                                    "rev" => GitRef::Rev(text.to_owned()),
                                    "tag" => GitRef::Tag(text.to_owned()),
                                    _ => GitRef::Branch(text.to_owned()),
                                });
                            }
                        }
                        "path" => path = self.read.string(value, "path"),
                        "package" => {
                            package = self
                                .read
                                .string(value, "package")
                                .filter(|&text| self.read.name(text, value.span))
                        }
                        _ => {}
                    }
                }
                let from = has(allowed, "version-from") && self.read.document.get(table, "version-from").is_some();
                if from && (version.is_some() || git.is_some() || path.is_some()) {
                    self.read.push(self.read.error(
                        "SR1003",
                        node.span,
                        format!("tool `{name}` combines `version-from` with another source"),
                        "choose one source",
                    ));
                    return None;
                }
                let source = match (version.is_some() || from, git, path) {
                    (_, Some(url), None) if reference.len() == 1 && registry_name.is_none() => Source::Git {
                        url: url.to_owned(),
                        reference: reference.remove(0),
                    },
                    (_, None, Some(path)) if reference.is_empty() && registry_name.is_none() => {
                        Source::Path(rooted(self.dir, path))
                    }
                    (true, None, None) if reference.is_empty() => {
                        Source::Registry(registry_name.unwrap_or("crates-io").into())
                    }
                    _ => {
                        let message = format!(
                            "`{name}` needs exactly one source: `version` (with an optional `registry`), `git` with \
                             one of `rev`, `tag`, or `branch`, or `path`"
                        );
                        self.read.push(
                            self.read
                                .error("SR1003", node.span, message, "ambiguous or missing source"),
                        );
                        return None;
                    }
                };
                Some(Requirement {
                    name: self.sym(package.unwrap_or(name))?,
                    version,
                    source,
                    shared: false,
                    features: Vec::new(),
                    default_features: None,
                })
            }
            _ => {
                let message = format!("`{name}` must be a version or a table");
                self.read
                    .push(self.read.error("SR1003", node.span, message, "invalid requirement"));
                None
            }
        }
    }

    /// A deps table of a package or of one crate (`krate`). An entry with a
    /// version or source has its requirement. Any other entry names something
    /// in the workspace, which [`super::Resolve`] resolves.
    fn deps(&mut self, table: &'d Table<'a>, class: DepClass, krate: Option<&str>, uses: &mut Vec<Use>) {
        for (key, node) in self.read.document.entries(table) {
            if !self.read.name(&key.name, key.span) {
                continue;
            }
            let dep = Use {
                name: key.name.to_string(),
                span: key.span,
                class,
                krate: krate.map(str::to_owned),
                lookup: key.name.to_string(),
                requirement: None,
                sourced: false,
                features: Vec::new(),
                cfg: Vec::new(),
                default_features: None,
                spec: DepSpec::default(),
            };
            // An array of tables gives the dependency a requirement for each platform.
            let variants = match &node.value {
                Value::Array(array) => {
                    let items: Vec<&Node<'a>> = self.read.document.items(array).collect();
                    let tables = !items.is_empty() && items.iter().all(|item| matches!(item.value, Value::Table(_)));
                    tables.then_some(items)
                }
                _ => None,
            };
            let Some(items) = variants else {
                uses.extend(self.entry(node, dep));
                continue;
            };
            let entries: Vec<Use> = items
                .into_iter()
                .filter_map(|item| self.entry(item, dep.clone()))
                .collect();
            // A condition that never holds can add a package to the lock without binding the name in Rust.
            // All entries still need one source. Resolution checks shared requirements too.
            let mut active = entries
                .iter()
                .filter(|entry| !entry.spec.condition().is_some_and(Condition::never));
            let mut written = entries.iter().filter_map(|entry| entry.requirement.as_ref());
            if active
                .next()
                .is_some_and(|first| active.any(|other| first.lookup != other.lookup))
                || written
                    .next()
                    .is_some_and(|first| written.any(|other| first.source != other.source))
            {
                let message = format!("the entries of `{}` name more than one source", key.name);
                self.read.push(
                    self.read
                        .error("SR1003", node.span, message, "more than one source")
                        .help("give each entry of a dependency the same source"),
                );
                continue;
            }
            uses.extend(entries);
        }
    }

    /// One entry of a deps table, from `dep` with its name. `None` when it is invalid, which this reports.
    fn entry(&mut self, node: &'d Node<'a>, mut dep: Use) -> Option<Use> {
        match &node.value {
            Value::Boolean(true) => {}
            Value::Array(_) => dep.features = self.read.feature_names(node, "features"),
            Value::String(_) => dep.requirement = Some(self.requirement(&dep.name, node, REQUIREMENT)?),
            Value::Table(table) => {
                let sourced = (self.read.document.entries(table)).any(|(field, _)| has(REQUIREMENT, &field.name));
                if let Some(member) = self.read.document.get(table, "member") {
                    if self.read.document.entries(table).any(|(field, _)| {
                        (has(REQUIREMENT, &field.name) && &*field.name != "version") || &*field.name == "package"
                    }) {
                        let message = format!("dependency `{}` names a member and another source or package", dep.name);
                        self.read
                            .push(self.read.error("SR1003", member.span, message, "conflicting sources"));
                        return None;
                    }
                    let name = self.read.string(member, "member")?;
                    if !self.read.name(name, member.span) {
                        return None;
                    }
                    dep.lookup = name.to_owned();
                    dep.sourced = true;
                    if let Some(version) = self.read.document.get(table, "version") {
                        let text = self.read.string(version, "version")?;
                        self.read.requirement_text(text, version.span)?;
                        dep.spec.member_version = Some(text.into());
                    }
                } else if sourced {
                    let requirement = self.requirement(&dep.name, node, DEP)?;
                    dep.lookup = self.names.text(requirement.name).to_owned();
                    dep.requirement = Some(requirement);
                    dep.sourced = (self.read.document.entries(table))
                        .any(|(field, _)| matches!(&*field.name, "registry" | "git" | "path"));
                }
                let check_keys = !sourced || dep.spec.member_version.is_some();
                self.spec(table, &mut dep, check_keys);
            }
            _ => {
                let message = format!("`{}` must be a version, `true`, a feature list, or a table", dep.name);
                self.read
                    .push(self.read.error("SR1003", node.span, message, "invalid dependency"));
                return None;
            }
        }
        Some(dep)
    }

    /// The use keys of a dependency table. `check` reports unknown keys, which
    /// [`Self::requirement`] already did for a table with a source.
    fn spec(&mut self, table: &'d Table<'a>, dep: &mut Use, check: bool) {
        dep.spec.artifact = self.artifacts(table).map(Box::new);
        let entries = if check {
            self.entries(table, DEP, &format!("dependency `{}`", dep.name))
        } else {
            self.read.document.entries(table).collect()
        };
        for (key, node) in entries {
            match &*key.name {
                "package" if dep.requirement.is_none() => {
                    if let Some(text) = self
                        .read
                        .string(node, "package")
                        .filter(|&text| self.read.name(text, node.span))
                    {
                        dep.lookup = text.to_owned();
                    }
                }
                "features" => dep.features = self.read.feature_names(node, "features"),
                "default-features" => {
                    dep.default_features = self.read.boolean(node, "default-features");
                    dep.spec.default_features = dep.default_features.unwrap_or(true);
                }
                "optional" => {
                    dep.spec.optional = self.read.boolean(node, "optional").unwrap_or(false);
                    if dep.spec.optional && dep.class == DepClass::Test {
                        let message = format!("test dependency `{}` cannot be optional", dep.name);
                        self.read.push(
                            self.read
                                .error("SR1002", key.span, message, "not allowed in `[test-deps]`")
                                .help("remove `optional`: test crates always have their test dependencies"),
                        );
                    }
                }
                "public" => dep.spec.public = self.read.boolean(node, "public").unwrap_or(false),
                // Its names are checked once the `[cfg]` of the package is known.
                "when" => {
                    dep.spec.when = self.read.string(node, "when").and_then(|text| {
                        let condition = self.condition(text, node.span)?;
                        Some(Box::new(super::DependencyTarget {
                            key: text.to_owned(),
                            condition,
                        }))
                    });
                    if let Some(Condition::Cfg(predicate)) = dep.spec.condition() {
                        self.whens.push((predicate.clone(), node.span));
                    }
                }
                "files" => {
                    if dep.class != DepClass::Normal || dep.krate.is_some() || !dep.spec.links() {
                        let message = "`files` needs a package dependency in `[deps]`".to_owned();
                        self.read
                            .push(self.read.error("SR1003", node.span, message, "wrong dependency"));
                        continue;
                    }
                    let Some(files) = self.read.table(node, "files") else {
                        continue;
                    };
                    for (name, entry) in self.read.document.entries(files) {
                        let Some(path) = self.read.string(entry, "dependency file") else {
                            continue;
                        };
                        if let Some(file) = super::DependencyFile::new(name.name.to_string(), path.to_owned()) {
                            dep.spec.files.push(file);
                        } else {
                            let message = format!("give `{}` an uppercase name and a package-relative path", name.name);
                            self.read.push(
                                self.read
                                    .error("SR1003", entry.span, message, "invalid dependency file"),
                            );
                        }
                    }
                }
                "cfg" => {
                    let valid = |text: &str| super::read::feature_name(text) || rustflags::custom(text);
                    dep.cfg = self.read.names_matching(node, "cfg", valid);
                }
                _ => {}
            }
        }
    }

    /// The file needs of a dependency entry.
    fn artifacts(&mut self, table: &'d Table<'a>) -> Option<Artifacts> {
        let artifact = self.read.document.get(table, "artifact");
        let mut target = None;
        let mut lib = false;
        for key in ["target", "lib"] {
            if let Some(node) = self.read.document.get(table, key) {
                if artifact.is_none() {
                    let message = format!("`{key}` requires `artifact`");
                    self.read
                        .push(self.read.error("SR1003", node.span, message, "no artifact kind"));
                }
                match key {
                    "lib" => lib = self.read.boolean(node, key).unwrap_or(false),
                    _ => {
                        if let Some(text) = self.read.string(node, key) {
                            if target_name(text) {
                                target = Some(self.sym(text)?);
                            } else {
                                let message = "`target` must be `host` or a target name".to_owned();
                                self.read
                                    .push(self.read.error("SR1003", node.span, message, "invalid target"));
                            }
                        }
                    }
                }
            }
        }
        let node = artifact?;
        let items = match &node.value {
            Value::String(text) => vec![(text.to_string(), node.span)],
            _ => self.read.strings(node, "artifact")?,
        };
        self.read.distinct(&items, format_args!("`artifact`"));
        if items.is_empty() {
            self.read.push(self.read.error(
                "SR1003",
                node.span,
                "`artifact` needs at least one kind".to_owned(),
                "empty list",
            ));
        }
        let mut kinds = Vec::new();
        for (text, span) in items {
            let (kind, name) = text
                .split_once(':')
                .map_or((text.as_str(), None), |(kind, name)| (kind, Some(name)));
            let kind = CrateKind::parse(kind).filter(|kind| {
                matches!(
                    kind,
                    CrateKind::Bin | CrateKind::Cdylib | CrateKind::Staticlib | CrateKind::ProcMacro
                )
            });
            let Some(kind) = kind else {
                let message = format!("invalid artifact kind `{text}`");
                self.read.push(
                    self.read
                        .error("SR1003", span, message, "invalid kind")
                        .help("use `bin`, `cdylib`, `staticlib`, or `proc-macro`, with an optional `:<name>`"),
                );
                continue;
            };
            if name.is_none_or(|name| self.read.crate_name(name, kind != CrateKind::Bin, span)) {
                let name = match name {
                    Some(name) => Some(self.sym(name)?),
                    None => None,
                };
                kinds.push((kind, name));
            }
        }
        Some(Artifacts { kinds, target, lib })
    }

    /// A platform condition, written at `span`. The caller checks its names.
    fn condition(&mut self, text: &str, span: Span) -> Option<Condition> {
        let message = match Condition::parse(text) {
            Ok(Condition::Target(name)) if name.is_empty() => "an empty condition names no target".to_owned(),
            Ok(condition) => return Some(condition),
            Err(error) => format!("`{text}` is not a platform condition: {}", error.message()),
        };
        self.read.push(
            self.read
                .error("SR1003", span, message, "invalid condition")
                .help("write `cfg(<predicate>)` or a target name"),
        );
        None
    }

    /// Checks each name of each condition against the cfgs of rustc and of this package. A condition of a
    /// `ui` crate also takes a feature, a build name such as `miri`, and `rustversion = "<predicate>"`.
    fn conditions(&mut self, parts: &Parts) {
        let whens = std::mem::take(&mut self.whens)
            .into_iter()
            .map(|(predicate, span)| (predicate, span, false));
        let cases = std::mem::take(&mut self.cases)
            .into_iter()
            .map(|(predicate, span)| (predicate, span, true));
        for (predicate, span, case) in whens.chain(cases) {
            let mut options = Vec::new();
            predicate.options(&mut |name, value| options.push((name, value)));
            for (name, value) in options {
                let found = match (case, name, value) {
                    (_, "miri", None) => None,
                    (true, "feature", Some(feature)) if feature_name(feature) => None,
                    (true, "rustversion", Some(atom)) => {
                        let any = crate::format::semver::Version::new(1, 0, 0);
                        (crate::toolchain::rustversion(atom, &any, None).is_none()).then(|| {
                            let message = format!("`{atom}` is not a predicate of rustversion that subrosa reads");
                            let help = "write `stable`, `beta`, `nightly`, `nightly(<date>)`, `stable(1.<minor>)`, \
                                        `since(1.<minor>)`, or `before(1.<minor>)`, where a date is `<year>-<month>-<day>`";
                            (message, help.to_owned())
                        })
                    }
                    (true, _, _) if class(name) == Class::Build => None,
                    _ => self.undeclared(parts, name, value),
                };
                if let Some((message, help)) = found {
                    self.read.push(
                        self.read
                            .error("SR1014", span, message, "not a platform fact")
                            .help(help),
                    );
                }
            }
        }
    }

    /// Why the option `name` or `name = "value"` cannot be in a condition of this package, and what to do.
    fn undeclared(&self, parts: &Parts, name: &str, value: Option<&str>) -> Option<(String, String)> {
        let sym = self.names.get(name.as_bytes());
        let declared = parts.cfgs.iter().find(|cfg| Some(cfg.name) == sym);
        let values = || declared.map(|cfg| cfg.values.iter().map(|&value| self.names.text(value)));
        let declare = format!("declare `{name}` in the `[cfg]` of this package");
        Some(match (class(name), declared, value) {
            (Class::Platform, ..) => return None,
            (Class::Build, ..) => (
                format!("`{name}` describes a build, not a platform"),
                "a condition tests the target platform: use a feature instead".to_owned(),
            ),
            (Class::Custom, None, _) => (format!("this package declares no cfg `{name}`"), declare),
            (Class::Custom, Some(cfg), None) if !cfg.values.is_empty() => (
                format!("cfg `{name}` takes a value"),
                format!("write `{name} = \"<value>\"`"),
            ),
            (Class::Custom, Some(cfg), Some(_)) if cfg.values.is_empty() => {
                (format!("cfg `{name}` takes no value"), format!("write `{name}` alone"))
            }
            (Class::Custom, Some(_), Some(value)) if !values()?.any(|known| known == value) => (
                format!("`{value}` is not a declared value of cfg `{name}`"),
                format!("add `{value}` to `{name}` in `[cfg]`"),
            ),
            (Class::Custom, ..) => return None,
        })
    }

    fn features(&mut self, node: &'d Node<'a>, refs: &mut Vec<Ref>) -> Vec<Feature> {
        let Some(table) = self.read.table(node, "features") else {
            return Vec::new();
        };
        let mut declared = Vec::new();
        for (key, node) in self.read.document.entries(table) {
            if !self.read.feature_key(key, "feature") {
                continue;
            }
            let Some(items) = self.read.strings(node, "feature") else {
                continue;
            };
            self.read.distinct(&items, format_args!("feature `{}`", key.name));
            for (text, span) in &items {
                let entry = match text.split_once('/') {
                    Some((dep, feature)) if let Some(alias) = dep.strip_prefix("dep:") => {
                        if is_name(alias) && feature_name(feature) {
                            refs.push(Ref {
                                name: alias.to_owned(),
                                feature: None,
                                span: *span,
                            });
                            Some((alias, Some(feature)))
                        } else {
                            None
                        }
                    }
                    Some((dep, feature)) => match dep.strip_suffix('?') {
                        Some(dep) => {
                            let message =
                                format!("`{text}` is the weak form of Cargo, and `{dep}/{feature}` is always weak");
                            self.read.push(
                                self.read
                                    .error("SR1013", *span, message, "not native syntax")
                                    .help(format!("write `\"{dep}/{feature}\"`, which never enables `{dep}`")),
                            );
                            continue;
                        }
                        None => (is_name(dep) && feature_name(feature)).then_some((dep, Some(feature))),
                    },
                    None => match text.strip_prefix("dep:") {
                        Some(dep) => is_name(dep).then_some((dep, None)),
                        None if feature_name(text) => continue,
                        None => None,
                    },
                };
                match entry {
                    Some((dep, feature)) => refs.push(Ref {
                        name: dep.to_owned(),
                        feature: feature.map(str::to_owned),
                        span: *span,
                    }),
                    None => {
                        let message =
                            format!("`{text}` is not `feature`, `dep:name`, `dep:name/feature` or `name/feature`");
                        self.read
                            .push(self.read.error("SR1003", *span, message, "invalid feature entry"));
                    }
                }
            }
            declared.push(FeatureDecl {
                name: key.name.to_string(),
                items,
            });
        }
        self.own_features(&declared);
        declared
            .into_iter()
            .filter_map(|decl| {
                Some(Feature {
                    name: self.sym(&decl.name)?,
                    enables: self.syms(&decl.items)?,
                })
            })
            .collect()
    }

    /// Reads named exclusive groups through the existing feature-name reader.
    fn feature_groups(&mut self, node: &'d Node<'a>) -> Vec<FeatureGroup> {
        let Some(table) = self.read.table(node, "feature-groups") else {
            return Vec::new();
        };
        let mut groups = Vec::new();
        for (key, node) in self.read.document.entries(table) {
            if !self.read.feature_key(key, "feature group") {
                continue;
            }
            let members = self.read.feature_names(node, "feature group");
            if let Value::Array(items) = &node.value
                && self.read.document.items(items).take(2).count() < 2
            {
                let message = format!("feature group `{}` requires at least two features", key.name);
                self.read
                    .push(self.read.error("SR1003", node.span, message, "group is too small"));
            }
            if let Some(group) = self.sym(&key.name) {
                groups.push((group, members));
            }
        }
        groups
    }

    /// Plain entries name features of this package. A feature can reach itself: a feature that is on stays on, as in
    /// Cargo.
    fn own_features(&mut self, declared: &[FeatureDecl]) {
        let known: FastSet<&str> = declared.iter().map(|decl| decl.name.as_str()).collect();
        for decl in declared {
            for (text, span) in &decl.items {
                if text.contains('/')
                    || text.starts_with("dep:")
                    || !feature_name(text)
                    || known.contains(text.as_str())
                {
                    continue;
                }
                let message = format!(
                    "feature `{}` enables `{text}`, which is not a feature of this package",
                    decl.name
                );
                let mut error = self.read.error("SR1013", *span, message, "no such feature");
                // In source order, so equally close names always suggest the same one.
                if let Some(close) = closest(text, declared.iter().map(|decl| decl.name.as_str())) {
                    error = error.help(format!("did you mean `{close}`?"));
                }
                self.read.push(error);
            }
        }
    }

    fn cfgs(&mut self, node: &'d Node<'a>) -> Vec<Cfg> {
        let Some(table) = self.read.table(node, "cfg") else {
            return Vec::new();
        };
        let mut cfgs = Vec::new();
        for (key, node) in self.read.document.entries(table) {
            let identifier = key.name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && key.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !identifier {
                let message = format!("invalid cfg name `{}`", key.name);
                self.read
                    .push(self.read.error("SR1005", key.span, message, "not an identifier"));
                continue;
            }
            if &*key.name == "feature" {
                let message = "`feature` is reserved: subrosa declares `cfg(feature)` from `[features]`".to_owned();
                self.read.push(self.read.error("SR1014", key.span, message, "reserved"));
                continue;
            }
            if let Some(values) = self.read.strings(node, "cfg values") {
                if !crate::format::cfg::declarable(&key.name, !values.is_empty()) {
                    let message = format!("`{}` is a cfg of rustc, so a package cannot declare it", key.name);
                    self.read.push(self.read.error("SR1014", key.span, message, "reserved"));
                    continue;
                }
                self.read.distinct(&values, format_args!("cfg `{}`", key.name));
                if let (Some(name), Some(values)) = (self.sym(&key.name), self.syms(&values)) {
                    cfgs.push(Cfg { name, values });
                }
            }
        }
        cfgs
    }

    /// `discover`: a list of the kinds that discovery finds.
    fn discover(&mut self, node: &'d Node<'a>) -> Vec<CrateKind> {
        let names = discover::KINDS.map(CrateKind::as_str);
        let items = self.read.strings(node, "discover").unwrap_or_default();
        self.read.distinct(&items, format_args!("`discover`"));
        (items.iter())
            .filter_map(|(text, span)| self.read.one_of(text, *span, "discover", &names))
            .filter_map(CrateKind::parse)
            .collect()
    }

    /// `kind`: one kind, or a list of the library kinds that rustc builds from one root.
    fn kinds(&mut self, node: &'d Node<'a>) -> Vec<CrateKind> {
        if !matches!(node.value, Value::Array(_)) {
            let kind = (self.read).choice(node, "kind", &CrateKind::ALL.map(CrateKind::as_str));
            return kind.and_then(CrateKind::parse).into_iter().collect();
        }
        let items = self.read.strings(node, "kind").unwrap_or_default();
        self.read.distinct(&items, format_args!("`kind`"));
        let mut kinds = Vec::new();
        for (text, span) in items {
            match CrateKind::parse(&text) {
                Some(kind @ (CrateKind::Lib | CrateKind::Cdylib | CrateKind::Staticlib)) => kinds.push(kind),
                _ => {
                    let message = format!("a `kind` list holds only `lib`, `cdylib`, and `staticlib`, found `{text}`");
                    self.read
                        .push(self.read.error("SR1003", span, message, "not a library kind"));
                }
            }
        }
        kinds
    }

    fn crates(&mut self, node: &'d Node<'a>, parts: &mut Parts) {
        let Some(table) = self.read.table(node, "crates") else {
            return;
        };
        for (key, node) in self.read.document.entries(table) {
            let (qualified, name) = match key.name.split_once(':') {
                Some((word, name)) => {
                    let Some(kind) = CrateKind::parse(word) else {
                        let message = format!("unknown crate kind `{word}` in `{}`", key.name);
                        self.read
                            .push(self.read.error("SR1003", key.span, message, "unknown kind"));
                        continue;
                    };
                    (Some(kind), name)
                }
                None => (None, key.name.as_ref()),
            };
            if !self.read.crate_name(name, false, key.span) {
                continue;
            }
            let Some(fields) = self.read.table(node, "crate") else {
                continue;
            };
            let mut decl = CrateDecl {
                key: key.name.to_string(),
                span: key.span,
                kind: Vec::new(),
                crate_types: None,
                path: None,
                edition: None,
                harness: None,
                requires: Vec::new(),
                test: None,
                doctest: None,
                doc: None,
                fail: Vec::new(),
                pass: Vec::new(),
                when: None,
                ignore: None,
                replaces: None,
            };
            for (field, value) in self.entries(fields, CRATE, &format!("crate `{}`", key.name)) {
                match &*field.name {
                    "kind" => decl.kind = self.kinds(value),
                    "crate-type" => decl.crate_types = Some(self.read.crate_types(value, false)),
                    "path" => decl.path = self.read.string(value, "path").map(str::to_owned),
                    "edition" => {
                        let mut found = Fields::default();
                        self.field(field, value, &mut found);
                        decl.edition = found.edition;
                    }
                    "harness" => {
                        decl.harness = self.read.boolean(value, "harness").map(|harness| (harness, field.span))
                    }
                    "test" => decl.test = self.read.boolean(value, "test").map(|test| (test, field.span)),
                    "doctest" => {
                        decl.doctest = self.read.boolean(value, "doctest").map(|doctest| (doctest, field.span))
                    }
                    "doc" => decl.doc = self.read.boolean(value, "doc").map(|doc| (doc, field.span)),
                    "requires" => {
                        let valid = |name: &str| {
                            name.split_once('/').is_none_or(|(dep, _)| !dep.is_empty())
                                && feature_name(name.split_once('/').map_or(name, |(_, feature)| feature))
                        };
                        decl.requires = self.read.names_matching(value, "requires", valid);
                    }
                    "fail" => decl.fail = self.cases(value, "fail"),
                    "pass" => decl.pass = self.cases(value, "pass"),
                    "when" => decl.when = self.case_condition(value, "when"),
                    "ignore" => decl.ignore = self.case_condition(value, "ignore"),
                    "replaces" => decl.replaces = self.replaces(value, name),
                    _ => {
                        if let Some(deps) = self.read.table(value, "deps") {
                            self.deps(deps, DepClass::Normal, Some(&key.name), &mut parts.uses);
                        }
                    }
                }
            }
            if let Some(kind) = qualified {
                if decl.kind.is_empty() {
                    decl.kind.push(kind);
                } else if decl.kind.first() != Some(&kind) {
                    let message = format!("the kind of crate `{}` must be `{}`", key.name, kind.as_str());
                    self.read
                        .push(self.read.error("SR1003", key.span, message, "conflicting kinds"));
                    continue;
                }
            }
            // A `ui` crate is a set of cases. Each case is a crate, and its file, its kind, and its package give its
            // root, its dependencies, its harness, and its tests.
            let ui = decl.kind == [CrateKind::Ui];
            let refused: &[&str] = if ui {
                &["path", "deps", "harness", "test", "doctest"]
            } else {
                &["fail", "pass", "when", "ignore", "replaces"]
            };
            for &refused in refused {
                if let Some(node) = self.read.document.get(fields, refused) {
                    let message = match ui {
                        true => format!("crate `{}` of kind `ui` takes no `{refused}`", key.name),
                        false => format!(
                            "only a crate of kind `ui` takes `{refused}`, and `{}` is not one",
                            key.name
                        ),
                    };
                    self.read
                        .push(self.read.error("SR1003", node.span, message, "not here"));
                }
            }
            let library = decl.kind.iter().any(|kind| kind.is_library());
            if library && !self.read.crate_name(name, true, key.span) {
                continue;
            }
            parts.crates.push(decl);
        }
        // Bare keys are unique in TOML. Qualified keys can overlap a bare key or another library kind.
        if parts.crates.iter().any(|decl| decl.key.contains(':')) {
            let mut declared = FastMap::<&str, Vec<&CrateDecl>>::default();
            for decl in &parts.crates {
                let same = declared.entry(decl.name()).or_default();
                if same
                    .iter()
                    .any(|other| decl.kind.first().is_none_or(|&kind| other.matches(kind)))
                {
                    let message = format!("two crate tables configure `{}` for the same kind", decl.name());
                    self.read
                        .push(self.read.error("SR1003", decl.span, message, "repeated target"));
                } else {
                    same.push(decl);
                }
            }
        }
    }

    /// `fail` or `pass` of a `ui` crate: each a pattern of files below the package
    /// ([`super::case_pattern`]), or `{ path = "<pattern>", when = "<condition>" }`.
    fn cases(&mut self, node: &'d Node<'a>, key: &str) -> Vec<(String, Span, Option<Condition>)> {
        let Value::Array(array) = &node.value else {
            return self
                .read
                .mismatch(node, key, "an array", &node.value)
                .unwrap_or_default();
        };
        let mut cases = Vec::new();
        for item in self.read.document.items(array) {
            let (pattern, when) = match &item.value {
                Value::String(pattern) => (pattern.to_string(), None),
                Value::Table(table) => {
                    let (mut pattern, mut when) = (None, None);
                    for (field, value) in self.entries(table, CASE, &format!("an entry of `{key}`")) {
                        match &*field.name {
                            "path" => pattern = self.read.string(value, "path").map(str::to_owned),
                            _ => when = self.case_condition(value, "when"),
                        }
                    }
                    let Some(pattern) = pattern else {
                        let message = format!("an entry of `{key}` needs `path`");
                        self.read
                            .push(self.read.error("SR1004", item.span, message, "declared here"));
                        continue;
                    };
                    (pattern, when)
                }
                other => {
                    self.read.mismatch::<()>(item, key, "a string or a table", other);
                    continue;
                }
            };
            if !super::case_pattern(&pattern) {
                let message = format!(
                    "a pattern of `{key}` names files below the package, with `*` in a name and `**` for each \
                     directory below, found `{pattern}`"
                );
                self.read
                    .push(self.read.error("SR1003", item.span, message, "not such a pattern"));
            }
            cases.push((pattern, item.span, when));
        }
        cases
    }

    /// A `when` or an `ignore` of a `ui` crate: a `cfg(…)`, whose names are checked with the `[cfg]` of
    /// the package.
    fn case_condition(&mut self, node: &'d Node<'a>, key: &str) -> Option<Condition> {
        let text = self.read.string(node, key)?;
        match self.condition(text, node.span)? {
            Condition::Cfg(predicate) => {
                self.cases.push((predicate.clone(), node.span));
                Some(Condition::Cfg(predicate))
            }
            Condition::Target(_) => {
                let message = format!("the `{key}` of a crate of kind `ui` is a `cfg(…)`, found `{text}`");
                self.read
                    .push(self.read.error("SR1003", node.span, message, "invalid condition"));
                None
            }
        }
    }

    /// `replaces` of the `ui` crate `name`: `{ crate = "<crate>", test = "<name>" }`, with
    /// its span. SR1004 for a key that it does not give.
    fn replaces(&mut self, node: &'d Node<'a>, name: &str) -> Option<(String, String, Span)> {
        let table = self.read.table(node, "replaces")?;
        let (mut krate, mut test) = (None, None);
        for (field, value) in self.entries(table, REPLACES, "`replaces`") {
            let text = self.read.string(value, &field.name).map(str::to_owned);
            match &*field.name {
                "crate" => krate = text,
                _ => test = text,
            }
        }
        for key in ["crate", "test"] {
            if self.read.document.get(table, key).is_none() {
                let message = format!("`replaces` of crate `{name}` needs `{key}`");
                self.read
                    .push(self.read.error("SR1004", node.span, message, "declared here"));
            }
        }
        Some((krate?, test?, node.span))
    }

    /// Each lint of a `[lints]` table, whether it has a `clippy` table, and whether it sets `workspace = false`, so its
    /// member takes no lint of the root. The root `[lints]` are the lints of the workspace, so the key is SR1003 there,
    /// and `true` is SR1003, because each member takes them with no key.
    fn lints(&mut self, node: &'d Node<'a>) -> (Vec<Lint>, bool, bool) {
        let (mut lints, mut clippy, mut apart) = (Vec::new(), false, false);
        let Some(table) = self.read.table(node, "lints") else {
            return (lints, clippy, apart);
        };
        for (key, node) in self.read.document.entries(table) {
            match (TOOLS.iter().find(|&&tool| tool == key.name), &node.value) {
                (Some(&tool), Value::Table(tool_table)) => {
                    clippy |= tool == "clippy";
                    for (key, node) in self.read.document.entries(tool_table) {
                        lints.extend(self.lint(Some(tool), key, node));
                    }
                }
                _ if &*key.name == "workspace" => match self.read.boolean(node, "workspace") {
                    Some(false) if self.role == Role::Member => apart = true,
                    Some(_) => {
                        let (message, label) = match self.role == Role::Member {
                            true => (
                                "`workspace` of `[lints]` takes only `false`",
                                "a member takes the root lints",
                            ),
                            false => (
                                "the root `[lints]` take no `workspace`",
                                "they are the lints of the workspace",
                            ),
                        };
                        let error = self.read.error("SR1003", node.span, message.to_owned(), label);
                        self.read.push(error);
                    }
                    None => {}
                },
                _ => lints.extend(self.lint(None, key, node)),
            }
        }
        (lints, clippy, apart)
    }

    fn lint(&mut self, tool: Option<&'static str>, key: &Key<'_>, node: &'d Node<'a>) -> Option<Lint> {
        let mut priority = 0;
        let level = match &node.value {
            Value::Table(table) => {
                let mut level = None;
                for (field, value) in self.entries(table, LINT, &format!("lint `{}`", key.name)) {
                    if &*field.name == "level" {
                        level = self.read.choice(value, "level", LEVELS);
                    } else {
                        priority = self.read.integer(value, "priority").unwrap_or(0);
                    }
                }
                if level.is_none() && self.read.document.get(table, "level").is_none() {
                    let message = format!("lint `{}` has no `level`", key.name);
                    self.read
                        .push(self.read.error("SR1004", node.span, message, "needs `level`"));
                }
                level
            }
            _ => self.read.choice(node, "lint level", LEVELS),
        }?;
        let lint = Lint {
            tool,
            name: key.name.to_string(),
            level,
            priority,
        };
        if !lint.valid_limit() {
            let message = format!("cannot force a warning for `{}`", key.name);
            self.read.push(
                self.read
                    .error("SR1003", node.span, message, "choose an ordinary level"),
            );
            return None;
        }
        Some(lint)
    }

    fn profiles(&mut self, node: &'d Node<'a>) -> Vec<Profile> {
        let mut profiles = Vec::new();
        let mut parents = Vec::new();
        let Some(table) = self.read.table(node, "profile") else {
            return profiles;
        };
        for (key, node) in self.read.document.entries(table) {
            if !self.read.name(&key.name, key.span) {
                continue;
            }
            let Some(fields) = self.read.table(node, "profile") else {
                continue;
            };
            let mut profile = Profile {
                name: key.name.to_string(),
                ..Profile::default()
            };
            let context = format!("[profile.{}]", key.name);
            for (field, value) in self.entries(fields, PROFILE, &context) {
                match &*field.name {
                    "inherits" => {
                        profile.inherits = self.read.string(value, "inherits").map(str::to_owned);
                        parents.push((profiles.len(), value.span));
                    }
                    "cfg" => {
                        profile.cfg = texts(self.read.names_matching(value, "cfg", rustflags::custom));
                    }
                    class @ ("deps" | "host") => {
                        let settings = if class == "deps" {
                            &mut profile.deps
                        } else {
                            &mut profile.host
                        };
                        if let Some(table) = self.read.table(value, class) {
                            let context = format!("[profile.{}.{class}]", key.name);
                            for (field, value) in self.entries(table, CLASS, &context) {
                                self.setting(field, value, settings);
                            }
                        }
                    }
                    "packages" => {
                        let Some(table) = self.read.table(value, "packages") else {
                            continue;
                        };
                        for (package, value) in self.read.document.entries(table) {
                            let Some(table) = self.read.table(value, &package.name) else {
                                continue;
                            };
                            let context = format!("[profile.{}.packages.{}]", key.name, package.name);
                            let mut settings = ProfileSettings::default();
                            for (field, value) in self.entries(table, CLASS, &context) {
                                self.setting(field, value, &mut settings);
                            }
                            profile.packages.push((package.name.to_string(), settings));
                        }
                    }
                    _ => self.setting(field, value, &mut profile.own),
                }
            }
            let builtin = BUILTIN_PROFILES.contains(&&*key.name);
            if builtin == profile.inherits.is_some() {
                let message = if builtin {
                    format!("built-in profile `{}` cannot inherit", key.name)
                } else {
                    format!("custom profile `{}` needs `inherits`", key.name)
                };
                self.read.push(self.read.error("SR1003", key.span, message, "profile"));
            }
            profiles.push(profile);
        }
        self.ancestry(&profiles, &parents);
        profiles
    }

    /// Reports each `inherits` that names no profile, or that leads back to its own profile. `parents` holds the
    /// index of each profile that inherits, and the span of the value.
    fn ancestry(&mut self, profiles: &[Profile], parents: &[(usize, Span)]) {
        for &(index, span) in parents {
            let mut next = profiles[index].inherits.as_deref();
            for step in 0..profiles.len() {
                let Some(parent) = next.filter(|parent| !BUILTIN_PROFILES.contains(parent)) else {
                    break;
                };
                let message = match profiles.iter().position(|profile| profile.name == parent) {
                    None if step == 0 => format!("profile `{parent}` does not exist"),
                    Some(found) if found == index => format!("profile `{}` inherits itself", profiles[index].name),
                    Some(found) => {
                        next = profiles[found].inherits.as_deref();
                        continue;
                    }
                    None => break,
                };
                self.read.push(self.read.error("SR1003", span, message, "inherits"));
                break;
            }
        }
    }

    fn setting(&mut self, key: &Key<'_>, node: &'d Node<'a>, settings: &mut ProfileSettings) {
        let name = &*key.name;
        match name {
            "opt-level" => {
                settings.opt_level = match &node.value {
                    Value::Integer(level @ 0..=3) => usize::try_from(*level).ok().map(|level| OPT_LEVEL[level]),
                    Value::String(level) => OPT_LEVEL[4..].iter().copied().find(|word| word == level),
                    _ => None,
                };
                if settings.opt_level.is_none() {
                    let message = "`opt-level` is 0, 1, 2, 3, \"s\", or \"z\"".to_owned();
                    self.read
                        .push(self.read.error("SR1003", node.span, message, "invalid level"));
                }
            }
            "debug" => settings.debug = self.read.choice(node, name, DEBUG),
            "split-debuginfo" => settings.split_debuginfo = self.read.choice(node, name, SPLIT_DEBUGINFO),
            "lto" => {
                settings.lto = match &node.value {
                    Value::Boolean(false) => Some("off"),
                    _ => self
                        .read
                        .choice(node, name, &["off", "thin", "fat"])
                        .map(|value| if value == "off" { "disabled" } else { value }),
                };
            }
            "codegen-units" => {
                settings.codegen_units = self
                    .read
                    .integer(node, name)
                    .and_then(|units| u32::try_from(units).ok().filter(|&units| units > 0));
                if settings.codegen_units.is_none() {
                    let message = "`codegen-units` is a positive integer".to_owned();
                    self.read
                        .push(self.read.error("SR1003", node.span, message, "invalid count"));
                }
            }
            "panic" => settings.panic = self.read.choice(node, name, PANIC),
            "strip" => settings.strip = self.read.boolean(node, name),
            "overflow-checks" => settings.overflow_checks = self.read.boolean(node, name),
            "debug-assertions" => settings.debug_assertions = self.read.boolean(node, name),
            "frame-pointers" => settings.frame_pointers = self.read.boolean(node, name),
            _ => settings.rustflags.extend(self.rustflags(node, None)),
        }
    }

    /// `rustflags`: rustc options, read as rustc reads its command line. SR1015 names the home of each
    /// option that has one, and SR1008 names a machine-local flag. In the `[target]` entry `platform`, a custom `--cfg` is
    /// the legacy form of the Cargo table, which each build names (SR1023).
    fn rustflags(&mut self, node: &'d Node<'a>, platform: Option<&str>) -> Vec<String> {
        let flags = self.read.strings(node, "rustflags").unwrap_or_default();
        for Misplaced {
            option,
            index,
            home,
            value,
        } in rustflags::misplaced(flags.iter().map(|(flag, _)| flag.as_str()))
        {
            if platform.is_some() && option == "--cfg" && value.as_deref().is_some_and(rustflags::custom) {
                continue;
            }
            let span = flags.get(index).map_or(node.span, |&(_, span)| span);
            let error = match home {
                Home::Machine => {
                    let message = "`target-cpu=native` is machine-local and cannot be a project flag".to_owned();
                    self.read
                        .error("SR1008", span, message, "machine-local")
                        .help(rustflags::shared_cpu(platform))
                }
                Home::Sr => {
                    let message = format!("`{option}` is set by subrosa for every invocation");
                    self.read
                        .error("SR1015", span, message, "set by subrosa")
                        .help("remove it")
                }
                Home::Profile(key) => {
                    let message = format!("`{option}` has a typed home: the profile key `{key}`");
                    self.read.error("SR1015", span, message, "has a typed home")
                }
                Home::Manifest(home) => {
                    let message = format!("`{option}` has a typed home: {home}");
                    let error = self.read.error("SR1015", span, message, "has a typed home");
                    match rustflags::rewrite(&option, value.as_deref()) {
                        Some(help) => error.help(help),
                        None => error,
                    }
                }
            };
            self.read.push(error);
        }
        flags.into_iter().map(|(flag, _)| flag).collect()
    }

    /// Reads the linker, compiler flags, test runner, toolchain, and profile for each target. SR1003 for a toolchain or
    /// a profile of a `cfg(…)` condition: only the compiler knows the facts of a target, and the entry selects the
    /// compiler.
    fn targets(&mut self, node: &'d Node<'a>) -> Vec<TargetFlags> {
        let mut targets = Vec::new();
        let Some(table) = self.read.table(node, "target") else {
            return targets;
        };
        for (key, node) in self.read.document.entries(table) {
            let platform = &*key.name;
            let condition = self.condition(platform, key.span);
            let context = format!("[target.\"{platform}\"]");
            let Some(table) = self.read.table(node, &context) else {
                continue;
            };
            let mut linker = None;
            let (mut rustflags, mut runner) = (Vec::new(), Vec::new());
            let (mut toolchain, mut profile) = (None, None);
            for (key, node) in self.entries(table, TARGET, &context) {
                match &*key.name {
                    name @ ("toolchain" | "profile") if !matches!(condition, Some(Condition::Target(_))) => {
                        let message =
                            format!("`{name}` of `{context}` needs the triple of one target, not a condition");
                        self.read
                            .push(self.read.error("SR1003", node.span, message, "needs a triple"));
                    }
                    "profile" => profile = self.profile_of(node),
                    "toolchain" => {
                        toolchain = self.read.string(node, "toolchain").map(str::to_owned);
                        if let Some(name) = toolchain.as_ref().filter(|name| !self.declares("toolchains", name)) {
                            let message = format!("`[toolchains]` has no toolchain `{name}`");
                            self.read
                                .push(self.read.error("SR1003", node.span, message, "no such toolchain"));
                        }
                    }
                    "linker" => {
                        linker = self.read.string(node, "linker").and_then(|value| {
                            if value.is_empty() || value.contains('\0') {
                                let message = "`linker` must name a program".to_owned();
                                self.read
                                    .push(self.read.error("SR1003", node.span, message, "invalid program"));
                                return None;
                            }
                            Some(value.to_owned())
                        });
                    }
                    "runner" => runner = self.runner(node),
                    _ => rustflags = self.rustflags(node, Some(platform)),
                }
            }
            if let Some(condition) = condition.filter(|condition| self.platform(condition, key.span)) {
                targets.push(TargetFlags {
                    condition,
                    linker,
                    rustflags,
                    runner,
                    toolchain,
                    profile,
                });
            }
        }
        targets
    }

    /// `runner`: the program that starts each test of the target, then its arguments. SR1003 for no program.
    fn runner(&mut self, node: &'d Node<'a>) -> Vec<String> {
        let words = self.read.strings(node, "runner").unwrap_or_default();
        if words.first().is_none_or(|(program, _)| program.is_empty()) {
            let message = "`runner` must name a program".to_owned();
            self.read
                .push(self.read.error("SR1003", node.span, message, "no program"));
        }
        texts(words)
    }

    /// Whether `condition` names platform facts alone, as a `[target]` entry needs: it holds for each unit of a
    /// target. SR1014 for each other name.
    fn platform(&mut self, condition: &Condition, span: Span) -> bool {
        let Condition::Cfg(predicate) = condition else {
            return true;
        };
        let mut names = Vec::new();
        predicate.options(&mut |name, _| names.push(name));
        let mut platform = true;
        for name in names {
            let (message, help) = match class(name) {
                Class::Platform => continue,
                Class::Build => (
                    format!("`{name}` describes a build, not a platform"),
                    "put a flag of one profile in the `rustflags` of that profile",
                ),
                Class::Custom => (
                    format!("`{name}` is no fact of a target"),
                    "a `[target]` condition names platform facts, such as `target_os`",
                ),
            };
            self.read.push(
                self.read
                    .error("SR1014", span, message, "not a platform fact")
                    .help(help),
            );
            platform = false;
        }
        platform
    }

    /// `[toolchain]`: the channel, the input of the `nightly` role, the target set (`targets`), and the
    /// standard libraries (`std`) and components (`components`) that each view of an installed toolchain holds.
    /// SR1003 for a name that is no target, and for a `nightly` that is no nightly or that a nightly `channel`
    /// makes void.
    fn toolchain(&mut self, node: &'d Node<'a>) -> Option<Toolchain> {
        let table = self.read.table(node, "toolchain")?;
        let mut toolchain = Toolchain {
            channel: None,
            targets: Vec::new(),
            std: Vec::new(),
            components: Vec::new(),
            nightly: None,
        };
        let mut nightly = None;
        for (key, node) in self.entries(table, TOOLCHAIN, "[toolchain]") {
            let name = &*key.name;
            if name == "channel" {
                toolchain.channel = self
                    .read
                    .string(node, "channel")
                    .filter(|&text| self.channel(text, node.span))
                    .map(str::to_owned);
                continue;
            }
            if name == "nightly" {
                let Some(text) = self.read.string(node, "nightly") else {
                    continue;
                };
                if text != "nightly" && !dated(text) {
                    let message = format!("`{text}` is not `nightly` or `nightly-YYYY-MM-DD`");
                    self.read
                        .push(self.read.error("SR1003", node.span, message, "invalid nightly"));
                    continue;
                }
                toolchain.nightly = Some(text.to_owned());
                nightly = Some(node.span);
                continue;
            }
            let items = self.read.strings(node, name).unwrap_or_default();
            for (text, span) in items.iter().filter(|_| name != "components") {
                if !target_name(text) {
                    let message = format!("`{text}` is not the name of a target");
                    self.read
                        .push(self.read.error("SR1003", *span, message, "invalid target"));
                }
            }
            self.read.distinct(&items, format_args!("`{name}`"));
            let items = texts(items);
            match name {
                "targets" => toolchain.targets = items,
                "std" => toolchain.std = items,
                _ => toolchain.components = items,
            }
        }
        if let Some(span) = nightly.filter(|_| super::nightly(Some(&toolchain)).is_none()) {
            let message = "a nightly `channel` serves the `nightly` role, so `nightly` has no effect".to_owned();
            let error = self.read.error("SR1003", span, message, "a second nightly");
            self.read
                .push(error.help("remove `nightly`, or set `channel` to a release"));
            toolchain.nightly = None;
        }
        Some(toolchain)
    }

    /// The target that the key `key` names. SR1003 for another value, such as the path of a target specification.
    fn target_of(&mut self, node: &'d Node<'a>, key: &str) -> Option<String> {
        let target = self.read.string(node, key)?;
        if !target_name(target) {
            let message = format!("`{target}` is not the name of a built-in target");
            self.read
                .push(self.read.error("SR1003", node.span, message, "invalid target"));
            return None;
        }
        Some(target.to_owned())
    }

    /// `[toolchains]`: each custom toolchain, by name. SR1005 for the name of a channel of Rust.
    fn toolchains(&mut self, node: &'d Node<'a>) -> Vec<(String, Custom)> {
        let mut toolchains = Vec::new();
        let Some(table) = self.read.table(node, "toolchains") else {
            return toolchains;
        };
        for (key, node) in self.read.document.entries(table) {
            if !self.read.name(&key.name, key.span) {
                continue;
            }
            if valid_channel(&key.name) {
                let message = format!(
                    "`{}` is a channel of Rust, and no custom toolchain takes its name",
                    key.name
                );
                self.read
                    .push(self.read.error("SR1005", key.span, message, "reserved name"));
                continue;
            }
            let what = format!("[toolchains.{}]", key.name);
            let Some(table) = self.read.table(node, &what) else {
                continue;
            };
            let (mut release, mut archives) = (None, Vec::new());
            for (field, node) in self.entries(table, CUSTOM, &what) {
                if &*field.name == "release" {
                    release = (self.read.string(node, "release"))
                        .filter(|&text| self.read.release("release", text, node.span))
                        .and_then(read::rust_release);
                } else if let Some(hosts) = self.read.table(node, "archives") {
                    for (host, node) in self.read.document.entries(hosts) {
                        let what = format!("[toolchains.{}.archives.{}]", key.name, host.name);
                        let archive = self.archive(node, &what);
                        archives.extend(archive.map(|archive| (host.name.to_string(), archive)));
                    }
                }
            }
            self.needs(table, &CUSTOM[..1], (&what, node.span));
            toolchains.extend(release.map(|release| (key.name.to_string(), Custom { release, archives })));
        }
        toolchains
    }

    /// The archive of the table `what`, `[toolchains.<name>.archives.<host>]`. SR1003 for a value of another form.
    fn archive(&mut self, node: &'d Node<'a>, what: &str) -> Option<Archive> {
        let table = self.read.table(node, what)?;
        let (mut url, mut hash) = (None, None);
        for (field, node) in self.entries(table, ARCHIVE, what) {
            let Some(text) = self.read.string(node, &field.name) else {
                continue;
            };
            let refused = if &*field.name == "url" {
                url = match Location::parse(text) {
                    Location::Url(url) => Some(url),
                    Location::Dir(_) => None,
                };
                url.is_none().then_some("a URL with `https://`")
            } else {
                hash = format!("sha256:{text}").parse().ok();
                hash.is_none().then_some("a SHA-256 of 64 lowercase hex digits")
            };
            if let Some(takes) = refused {
                let message = format!("`{}` of `{what}` takes {takes}", field.name);
                self.read
                    .push(self.read.error("SR1003", node.span, message, "invalid value"));
            }
        }
        self.needs(table, ARCHIVE, (what, node.span));
        Some(Archive { url: url?, hash: hash? })
    }

    /// SR1004 for each key of `keys` that the table `what` at `span` lacks.
    fn needs(&mut self, table: &'d Table<'a>, keys: &[ManifestKey], (what, span): (&str, Span)) {
        for key in keys {
            if self.read.document.get(table, key.name).is_none() {
                let message = format!("`{what}` needs `{}`", key.name);
                self.read
                    .push(self.read.error("SR1004", span, message, "incomplete table"));
            }
        }
    }

    /// Whether the root table `table` has the entry `name`.
    fn declares(&self, table: &str, name: &str) -> bool {
        let document = self.read.document;
        let table = document.table(document.root(), table).ok().flatten();
        table.is_some_and(|table| document.get(table, name).is_some())
    }

    /// `[env]`: each variable that each action and program gets, a string or `{ path = "…" }` below the
    /// root or the root itself. `{ git = "revision" }` is the commit of `HEAD`, which only a compile gets. SR1005
    /// identifies a reserved name. SR1003 identifies a path outside the root.
    fn env(&mut self, node: &'d Node<'a>) -> Vec<(String, EnvValue)> {
        let mut env = Vec::new();
        let Some(table) = self.read.table(node, "env") else {
            return env;
        };
        for (key, node) in self.read.document.entries(table) {
            let name = key.name.to_string();
            if reserved(&name) {
                let message = format!("`{name}` is a variable that subrosa controls, or that no host can hold");
                let error = self.read.error("SR1005", key.span, message, "reserved name");
                self.read.push(error.help("give the variable another name"));
                continue;
            }
            let value = match &node.value {
                Value::String(text) => EnvValue::Text(text.to_string()),
                Value::Table(table) => {
                    let (mut path, mut git) = (None, None);
                    for (key, node) in self.entries(table, ENV, "an entry of `[env]`") {
                        match &*key.name {
                            "path" => path = self.read.string(node, "path"),
                            _ => git = self.read.string(node, "git"),
                        }
                    }
                    match (path, git) {
                        (None, Some("revision")) => EnvValue::Revision,
                        (Some(path), None) if matches!(path, "" | ".") || below(path) => {
                            EnvValue::Path(path.to_owned())
                        }
                        (Some(path), None) => {
                            let message = format!("`{name}` must name the root or a path below it, found `{path}`");
                            self.read
                                .push(self.read.error("SR1003", node.span, message, "not below the root"));
                            continue;
                        }
                        _ => {
                            let message = format!(
                                "`{name}` of `[env]` needs a workspace-relative `path`, or `git = \"revision\"`"
                            );
                            self.read
                                .push(self.read.error("SR1004", node.span, message, "not one of them"));
                            continue;
                        }
                    }
                }
                other => {
                    self.read.mismatch::<()>(
                        node,
                        &name,
                        "a string, `{ path = \"…\" }`, or `{ git = \"revision\" }`",
                        other,
                    );
                    continue;
                }
            };
            env.push((name, value));
        }
        env
    }

    /// `[vendor] dir`: the directory below the root that holds the sources of each lock. A path that leaves the
    /// root, or names it, is SR1003, because `sr vendor` replaces what the directory holds.
    fn vendor(&mut self, node: &'d Node<'a>) -> Option<String> {
        let table = self.read.table(node, "vendor")?;
        let mut dir = None;
        for (_, node) in self.entries(table, VENDOR, "[vendor]") {
            let Some(text) = self.read.string(node, "dir") else {
                continue;
            };
            match below(text) {
                true => dir = Some(text.to_owned()),
                false => {
                    let message = format!("`dir` must name a directory below the root, not `{text}`");
                    self.read
                        .push(self.read.error("SR1003", node.span, message, "not below the root"));
                }
            }
        }
        if dir.is_none() && self.read.document.get(table, "dir").is_none() {
            let message = "`[vendor]` needs `dir`, the directory of the sources of each lock".to_owned();
            self.read
                .push(self.read.error("SR1004", node.span, message, "no `dir`"));
        }
        dir
    }

    /// Whether `[format] engine` is `rustfmt`. SR1003 for a value other than `native` and `rustfmt`.
    fn format(&mut self, node: &'d Node<'a>) -> bool {
        let Some(table) = self.read.table(node, "format") else {
            return false;
        };
        let engine = self.entries(table, FORMAT, "[format]").pop();
        engine.is_some_and(|(_, node)| self.read.choice(node, "engine", ENGINES) == Some("rustfmt"))
    }

    /// The root test settings. SR1003 reports an invalid limit or variable name.
    fn test(&mut self, node: &'d Node<'a>) -> TestSettings {
        let mut test = TestSettings::default();
        let Some(table) = self.read.table(node, "test") else {
            return test;
        };
        for (key, node) in self.entries(table, TEST, "[test]") {
            match &*key.name {
                "groups" => test.groups = self.groups(node),
                "unset-env" => {
                    let names = self.read.strings(node, "unset-env").unwrap_or_default();
                    for (name, span) in &names {
                        if !crate::sys::process::variable_name(name) {
                            let message = "each entry in `unset-env` must be a variable name".to_owned();
                            self.read
                                .push(self.read.error("SR1003", *span, message, "invalid name"));
                        }
                    }
                    self.read.distinct(&names, format_args!("`unset-env`"));
                    test.unset_env = texts(names);
                }
                "select" => {
                    let words = texts(self.read.strings(node, "select").unwrap_or_default());
                    match Selector::parse(&words.join(" ")) {
                        Ok(selector) => test.select = Some(selector).filter(|selector| !selector.text.is_empty()),
                        Err(why) => {
                            let message = format!("`select` of `[test]`: {why}");
                            self.read
                                .push(self.read.error("SR1003", node.span, message, "no selector"));
                        }
                    }
                }
                "reuse" => test.reuse = self.read.boolean(node, "reuse").unwrap_or(test.reuse),
                name => {
                    let value = self.limit(node, name);
                    match name {
                        "timeout" => test.timeout = value.or(test.timeout),
                        "slow" => test.slow = value.or(test.slow),
                        _ => test.retries = value.unwrap_or(test.retries),
                    }
                }
            }
        }
        test
    }

    /// The value of `timeout`, `slow`, or `retries` of `[test]` or of a group: a whole number of seconds above 0, or for
    /// `retries` a count. SR1003 for another value.
    fn limit(&mut self, node: &'d Node<'a>, name: &str) -> Option<u32> {
        let value = self.read.integer(node, name)?;
        let least = i64::from(name != "retries");
        let fits = u32::try_from(value).ok().filter(|_| value >= least);
        if fits.is_none() {
            let message = match least {
                0 => format!("`{name}` must be a count of 0 or more, found {value}"),
                _ => format!("`{name}` must be a whole number of seconds above 0, found {value}"),
            };
            self.read
                .push(self.read.error("SR1003", node.span, message, "out of range"));
        }
        fits
    }

    /// `[test.groups.<name>]`: `tests`, an array of selectors, and at least one of `threads`,
    /// `cores`, `timeout`, `slow`, `retries`, `fixtures`, and `process`. SR1004 for a group with no selector or no setting.
    /// SR1003 for an invalid value, including a case selector for `process` or `fixtures`.
    fn groups(&mut self, node: &'d Node<'a>) -> Vec<TestGroup> {
        let mut groups = Vec::new();
        let Some(table) = self.read.table(node, "groups") else {
            return groups;
        };
        for (key, node) in self.read.document.entries(table) {
            let context = super::group_table(&key.name);
            let Some(entries) = self.read.table(node, &context) else {
                continue;
            };
            let mut group = TestGroup {
                name: key.name.to_string(),
                tests: Vec::new(),
                fixtures: Vec::new(),
                threads: None,
                cores: None,
                timeout: None,
                slow: None,
                retries: None,
                process: None,
            };
            let (mut settings, mut tests, mut named) = (0, false, Vec::new());
            for (key, node) in self.entries(entries, GROUP, &context) {
                match &*key.name {
                    // A fault of `tests` gives its own SR1003. Only a missing or empty `tests` is SR1004.
                    "tests" => {
                        let texts = self.read.strings(node, "tests");
                        tests = texts.as_ref().is_none_or(|texts| !texts.is_empty());
                        for (text, span) in texts.unwrap_or_default() {
                            match Selector::parse(&text) {
                                Ok(selector) if selector.text.is_empty() => {
                                    let message = format!("a selector of `tests` of `{context}` is empty");
                                    self.read.push(self.read.error("SR1003", span, message, "no term"));
                                }
                                Ok(selector) => {
                                    if selector.names_tests() {
                                        named.push((selector.text.clone(), span));
                                    }
                                    group.tests.push(selector);
                                }
                                Err(why) => {
                                    let message = format!("a selector of `tests` of `{context}`: {why}");
                                    self.read.push(self.read.error("SR1003", span, message, "no selector"));
                                }
                            }
                        }
                        continue;
                    }
                    "fixtures" => {
                        let bindings = self.read.strings(node, "fixtures").unwrap_or_default();
                        if bindings.is_empty() {
                            continue;
                        }
                        for (text, span) in bindings {
                            if let Some((name, bin)) = fixture(&text) {
                                group.fixtures.push((name.to_owned(), bin.to_owned()));
                            } else {
                                let message = "a fixture needs `NAME=PACKAGE/BIN` with a free variable name".to_owned();
                                self.read
                                    .push(self.read.error("SR1003", span, message, "invalid fixture"));
                            }
                        }
                    }
                    "cores" => {
                        group.cores = match &node.value {
                            Value::String(text) if &**text == "all" => Some(Cores::All),
                            Value::Integer(count) => {
                                u32::try_from(*count).ok().filter(|&count| count > 0).map(Cores::Count)
                            }
                            _ => None,
                        };
                        if group.cores.is_none() {
                            let message = "`cores` must be a count above 0, or `\"all\"`".to_owned();
                            self.read
                                .push(self.read.error("SR1003", node.span, message, "wrong value"));
                        }
                    }
                    "threads" => {
                        group.threads = self.read.integer(node, "threads").and_then(|value| {
                            let fits = u32::try_from(value).ok().filter(|&threads| threads > 0);
                            if fits.is_none() {
                                let message = format!("`threads` must be a count above 0, found {value}");
                                self.read
                                    .push(self.read.error("SR1003", node.span, message, "out of range"));
                            }
                            fits
                        });
                    }
                    "timeout" => group.timeout = self.limit(node, "timeout"),
                    "slow" => group.slow = self.limit(node, "slow"),
                    "retries" => group.retries = self.limit(node, "retries"),
                    _ => {
                        group.process = match &node.value {
                            Value::String(text) if &**text == "each" => Some(Process::Each),
                            Value::String(text) if &**text == "shared" => Some(Process::Shared),
                            _ => None,
                        };
                        if group.process.is_none() {
                            let message = "`process` must be `\"each\"` or `\"shared\"`".to_owned();
                            self.read
                                .push(self.read.error("SR1003", node.span, message, "wrong value"));
                        }
                    }
                }
                settings += 1;
            }
            if group.process.is_some() || !group.fixtures.is_empty() {
                for (text, span) in named {
                    if !group.fixtures.is_empty() {
                        let message =
                            format!("the selector `{text}` of `{context}` must select whole binaries for `fixtures`");
                        self.read.push(self.read.error("SR1003", span, message, "names a test"));
                        continue;
                    }
                    let message = format!(
                        "the selector `{text}` of `{context}` names a test, and `process` sets how each case of a test \
                         binary runs"
                    );
                    let error = self.read.error("SR1003", span, message, "names a test");
                    self.read.push(error.help(
                        "select whole crates with `package:`, `crate:`, and `kind:`, and put the other selector in \
                         a group of its own",
                    ));
                }
            }
            if !tests {
                let message = format!("`{context}` takes no test: give `tests` at least one selector");
                self.read
                    .push(self.read.error("SR1004", key.span, message, "no selector"));
            }
            if settings == 0 {
                let message = format!(
                    "`{context}` sets nothing: give it `threads`, `cores`, `timeout`, `slow`, `retries`, `fixtures`, or `process`"
                );
                self.read
                    .push(self.read.error("SR1004", key.span, message, "no setting"));
            }
            groups.push(group);
        }
        groups
    }

    /// `[registries]`: each alternative registry and the URL of its sparse index, with `sparse+` or with no prefix.
    /// `crates-io` is reserved, and an index that a registry serves over git is SR1003.
    fn registries(&mut self, node: &'d Node<'a>) -> Vec<(String, String)> {
        let mut registries = Vec::new();
        let Some(table) = self.read.table(node, "registries") else {
            return registries;
        };
        for (key, node) in self.read.document.entries(table) {
            if !self.read.name(&key.name, key.span) {
                continue;
            }
            if &*key.name == crate::source::CRATES_IO {
                let message =
                    "`crates-io` is the name of crates.io: the machine key `index` names its index".to_owned();
                self.read
                    .push(self.read.error("SR1005", key.span, message, "reserved name"));
                continue;
            }
            let what = format!("[registries.{}]", key.name);
            let Some(table) = self.read.table(node, &what) else {
                continue;
            };
            for (field, node) in self.entries(table, REGISTRY, &what) {
                let Some(text) = self.read.string(node, &field.name) else {
                    continue;
                };
                match Location::parse(text) {
                    Location::Url(url) => registries.push((key.name.to_string(), url)),
                    Location::Dir(_) => {
                        let message = format!(
                            "`index` of `{}` must be the URL of a sparse index, with `https://`: subrosa reads no index \
                             over git",
                            key.name
                        );
                        self.read.push(
                            self.read
                                .error("SR1003", node.span, message, "not the URL of a sparse index"),
                        );
                    }
                }
            }
            if !registries.iter().any(|(name, _)| *name == *key.name)
                && self.read.document.get(table, "index").is_none()
            {
                let message = format!("`{what}` needs `index`, the URL of its sparse index");
                self.read
                    .push(self.read.error("SR1004", node.span, message, "no `index`"));
            }
        }
        registries
    }

    fn patches(&mut self, node: &'d Node<'a>) -> Vec<Patch> {
        let mut patches = Vec::new();
        let Some(table) = self.read.table(node, "patch") else {
            return patches;
        };
        for (key, node) in self.read.document.entries(table) {
            if !self.read.name(&key.name, key.span) {
                continue;
            }
            let Value::Table(fields) = &node.value else {
                let message = format!("patch `{}` must be a source table", key.name);
                self.read
                    .push(self.read.error("SR1003", node.span, message, "not a table"));
                continue;
            };
            if let Some(requirement) = self.requirement(&key.name, node, PATCH) {
                let mut scope = |field| {
                    let value = self.read.document.get(fields, field)?;
                    let text = self.read.string(value, field)?;
                    self.read.name(text, value.span).then(|| text.to_owned())
                };
                let name = self.names.text(requirement.name).to_owned();
                patches.push(Patch {
                    alias: (name != key.name).then(|| key.name.to_string()),
                    domain: scope("domain"),
                    from: scope("from"),
                    name,
                    version: requirement.version,
                    source: requirement.source,
                });
            }
        }
        patches
    }

    fn policy(&mut self, node: &'d Node<'a>, settings: &mut Settings, parts: &mut Parts) {
        let Some(table) = self.read.table(node, "policy") else {
            return;
        };
        for (key, node) in self.entries(table, POLICY, "[policy]") {
            let name = &*key.name;
            if !PACKAGE_POLICY.contains(&name) && self.role == Role::Member {
                let message = format!("`policy.{name}` is only allowed in the root manifest");
                self.read
                    .push(self.read.error("SR1002", key.span, message, "not allowed in a member"));
                continue;
            }
            match name {
                "duplicates" => settings.duplicates = self.read.choice(node, name, DUPLICATES),
                "required" => {
                    settings.required = self
                        .read
                        .strings(node, name)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|(text, span)| self.read.one_of(&text, span, name, REQUIRED))
                        .collect();
                }
                "unify-exempt" => {
                    settings.unify_exempt = texts(
                        self.read
                            .names_matching(node, name, |value| value == "*" || is_name(value)),
                    );
                }
                "min-publish-age" => {
                    settings.min_publish_age =
                        (self.read.string(node, name)).and_then(|text| self.age(text, node.span));
                }
                "allow" => settings.allow = self.allow(node),
                "supply-chain" => {
                    if let Some(table) = self.read.table(node, name) {
                        match super::supply::read(self.read.document, table) {
                            Ok(policy) => settings.supply = Some(Box::new(policy)),
                            Err(why) => {
                                self.read
                                    .push(self.read.error("SR1003", node.span, why, "invalid supply-chain policy"))
                            }
                        }
                    }
                }
                "targets" => {
                    parts.first.get_or_insert(key.span);
                    let targets = self.read.table(node, "policy.targets");
                    for (target, node) in targets.into_iter().flat_map(|table| self.read.document.entries(table)) {
                        let name = &*target.name;
                        if name != "*" && !target_name(name) {
                            let message = format!("`{name}` is not the name of a target");
                            self.read
                                .push(self.read.error("SR1003", target.span, message, "invalid target"));
                        }
                        let policy = self.feature_sets(node, "targets", parts);
                        parts
                            .target_policy
                            .extend(policy.map(|policy| (name.to_owned(), policy)));
                    }
                }
                _ => {
                    parts.first.get_or_insert(key.span);
                    match name {
                        "features" => parts.feature_policy = self.feature_sets(node, "features", parts),
                        _ => parts.test_policy = self.feature_sets(node, "test-features", parts),
                    }
                }
            }
        }
    }

    /// The feature sets of the key `key` of `[policy]`: a mode, or a list. An entry of the list is a feature, a
    /// `mode:<name>`, or an array of the features that one context turns on together.
    fn feature_sets(&mut self, node: &'d Node<'a>, key: &'static str, parts: &mut Parts) -> Option<FeaturePolicy> {
        let Value::Array(array) = &node.value else {
            return self.read.choice(node, key, FEATURE_MODES).map(FeaturePolicy::Mode);
        };
        let (mut sets, mut alone) = (Vec::new(), Vec::new());
        for item in self.read.document.items(array) {
            let set = match &item.value {
                Value::Array(names) => {
                    if self.read.document.items(names).next().is_none() {
                        let message = format!("a set of `{key}` names no feature");
                        let error = self.read.error("SR1003", item.span, message, "empty set");
                        self.read
                            .push(error.help("write `\"mode:none\"` for the context with no feature"));
                        continue;
                    }
                    let set = self.read.feature_names(item, key);
                    parts
                        .policy_features
                        .extend(set.iter().cloned().map(|name| (key, name)));
                    set
                }
                Value::String(text) => {
                    let mode = text.strip_prefix("mode:");
                    if !mode.map_or_else(|| feature_name(text), |mode| FEATURE_MODES.contains(&mode)) {
                        let message = format!("invalid name `{text}` in `{key}`");
                        self.read
                            .push(self.read.error("SR1005", item.span, message, "invalid name"));
                        continue;
                    }
                    let name = (text.to_string(), item.span);
                    alone.push(name.clone());
                    if mode.is_none() {
                        parts.policy_features.push((key, name.clone()));
                    }
                    vec![name]
                }
                other => {
                    let expected = "a feature, a mode, or an array of features";
                    self.read.mismatch::<()>(item, key, expected, other);
                    continue;
                }
            };
            sets.push(texts(set));
        }
        self.read.distinct(&alone, format_args!("`{key}`"));
        Some(FeaturePolicy::List(sets))
    }

    /// `[policy] min-publish-age` in seconds: `"0"`, or a whole number, one space, and a unit.
    fn age(&mut self, text: &str, span: Span) -> Option<u64> {
        let seconds = match text.split_once(' ') {
            _ if text == "0" => Some(0),
            Some((count, unit)) => {
                let unit = match unit.strip_suffix('s').unwrap_or(unit) {
                    "minute" => 60,
                    "hour" => 3_600,
                    "day" => 86_400,
                    "week" => 604_800,
                    _ => 0,
                };
                (count.bytes().all(|byte| byte.is_ascii_digit()) && unit > 0)
                    .then(|| count.parse::<u64>().ok()?.checked_mul(unit))
                    .flatten()
                    .filter(|&seconds| i64::try_from(seconds).is_ok())
            }
            None => None,
        };
        if seconds.is_none() {
            let message = format!(
                "`min-publish-age` must be \"0\" or a number and `minutes`, `hours`, `days`, or `weeks`, found `{text}`"
            );
            self.read.push(self.read.error("SR1003", span, message, "invalid span"));
        }
        seconds
    }

    /// `[policy.allow]`: an array of entries for each rule. The scope of an entry is unique in its rule.
    fn allow(&mut self, node: &'d Node<'a>) -> Vec<Allowance> {
        let mut allow = Vec::new();
        let Some(table) = self.read.table(node, "allow") else {
            return allow;
        };
        for (key, node) in self.entries(table, RULES, "[policy.allow]") {
            let index = ALLOW.iter().position(|rule| *rule == &*key.name).unwrap_or_default();
            let what = format!("policy.allow.{}", ALLOW[index]);
            let Value::Array(array) = &node.value else {
                self.read.mismatch::<()>(node, &what, "an array of tables", &node.value);
                continue;
            };
            let first = allow.len();
            for item in self.read.document.items(array) {
                let Some(entry) = self.allowance(item, index, &what) else {
                    continue;
                };
                if allow[first..]
                    .iter()
                    .any(|earlier: &Allowance| earlier.scope == entry.scope)
                {
                    let (Scope::Package(name) | Scope::Registry(name)) = &entry.scope;
                    let message = format!("`{name}` has two entries in `[policy.allow] {}`", ALLOW[index]);
                    self.read
                        .push(self.read.error("SR1003", item.span, message, "repeated"));
                    continue;
                }
                allow.push(entry);
            }
        }
        allow
    }

    /// One entry of the rule `ALLOW[index]`. `None` when it breaks a rule, which it reports.
    fn allowance(&mut self, item: &'d Node<'a>, index: usize, what: &str) -> Option<Allowance> {
        let table = self.read.table(item, what)?;
        let errors = self.read.errors.len();
        let mut seen = Vec::new();
        let (mut scope, mut buckets, mut aliases, mut reason, mut expires) =
            (None, Vec::new(), Vec::new(), String::new(), None);
        for (key, node) in self.entries(table, ALLOW_KEYS[index], &format!("an entry of `{what}`")) {
            seen.push(&*key.name);
            match &*key.name {
                "package" | "registry" => {
                    let name = (self.read.string(node, &key.name)).filter(|&text| self.read.name(text, node.span));
                    scope = name.map(|name| match &*key.name {
                        "package" => Scope::Package(name.to_owned()),
                        _ => Scope::Registry(name.to_owned()),
                    });
                }
                "buckets" => buckets = self.buckets(node),
                "aliases" => aliases = self.aliases(node),
                "reason" => {
                    reason = self.read.string(node, "reason").unwrap_or("-").to_owned();
                    if reason.trim().is_empty() {
                        let message = "`reason` must say why the entry holds".to_owned();
                        self.read.push(self.read.error("SR1003", node.span, message, "empty"));
                    }
                }
                _ => expires = self.date(node),
            }
        }
        let scopes = seen
            .iter()
            .filter(|key| matches!(**key, "package" | "registry"))
            .count();
        let needs = match has(ALLOW_KEYS[index], "registry") {
            true => "`package` or `registry`",
            false => "`package`",
        };
        for (missing, key) in [
            (scopes == 0, needs),
            (index == 0 && !seen.contains(&"buckets"), "`buckets`"),
            (index == 3 && !seen.contains(&"aliases"), "`aliases`"),
            (!seen.contains(&"reason"), "a `reason`"),
        ] {
            if missing {
                let message = format!("an entry of `{what}` needs {key}");
                self.read
                    .push(self.read.error("SR1004", item.span, message, "incomplete entry"));
            }
        }
        if scopes > 1 {
            let message = format!("an entry of `{what}` takes `package` or `registry`, not both");
            self.read
                .push(self.read.error("SR1003", item.span, message, "two scopes"));
        }
        (self.read.errors.len() == errors).then_some(())?;
        Some(Allowance {
            rule: ALLOW[index],
            scope: scope?,
            buckets,
            aliases,
            reason,
            expires,
        })
    }

    /// The `aliases` of an entry of `unused-dependencies`: at least one name of a dependency entry, each once.
    fn aliases(&mut self, node: &'d Node<'a>) -> Vec<String> {
        let Some(items) = self.read.strings(node, "aliases") else {
            return Vec::new();
        };
        self.read.distinct(&items, format_args!("`aliases`"));
        if items.is_empty() {
            let message = "`aliases` names at least one dependency entry".to_owned();
            self.read.push(self.read.error("SR1003", node.span, message, "too few"));
        }
        let mut aliases = Vec::with_capacity(items.len());
        for (text, span) in items {
            if self.read.name(&text, span) {
                aliases.push(text);
            }
        }
        aliases
    }

    /// The `buckets` of a duplicate: at least one bucket, each once, sorted. One bucket allows two sources of that
    /// bucket. Each problem is reported.
    fn buckets(&mut self, node: &'d Node<'a>) -> Vec<Bucket> {
        let Some(items) = self.read.strings(node, "buckets") else {
            return Vec::new();
        };
        let mut buckets = Vec::new();
        for (text, span) in &items {
            match Bucket::parse(text) {
                Some(bucket) => buckets.push(bucket),
                None => {
                    let message = format!("invalid bucket `{text}`: write a bucket such as `1`, `0.9`, or `0.0.3`");
                    self.read
                        .push(self.read.error("SR1003", *span, message, "invalid bucket"));
                }
            }
        }
        self.read.distinct(&items, format_args!("`buckets`"));
        if items.is_empty() {
            let message = "`buckets` names at least one bucket of the duplicate".to_owned();
            self.read.push(self.read.error("SR1003", node.span, message, "too few"));
        }
        buckets.sort_unstable();
        buckets
    }

    /// An `expires` date: 00:00 UTC of a local date, in seconds since the Unix epoch.
    fn date(&mut self, node: &'d Node<'a>) -> Option<i64> {
        if let Value::Datetime(Datetime {
            date: Some(date),
            time: None,
            offset: None,
        }) = node.value
        {
            return Some(date.unix_days() * 86_400);
        }
        let message = "`expires` must be a date such as 2026-11-01".to_owned();
        self.read
            .push(self.read.error("SR1003", node.span, message, "not a date"));
        None
    }

    /// The entries of a `members` key: patterns, paths whose `*` segments match one directory each. An entry of
    /// `[workspace] members` that starts with `!` names a directory that holds no member, as a path of names.
    /// A domain takes no such entry.
    fn patterns(&mut self, node: &'d Node<'a>, workspace: bool) -> Vec<String> {
        let root_package = workspace && self.read.document.get(self.read.document.root(), "package").is_some();
        let mut patterns = Vec::new();
        for (text, span) in self.read.strings(node, "members").unwrap_or_default() {
            let bang = text.starts_with('!');
            let message = match (bang, workspace) {
                (true, false) => {
                    format!("`{text}` is no pattern of a domain: a `!` entry belongs in `[workspace] members`")
                }
                (false, true) if text == "." && !root_package => {
                    "`.` in `workspace.members` requires a root package".to_owned()
                }
                _ if entry(&text, root_package) => {
                    patterns.push(text);
                    continue;
                }
                (true, true) => format!("`{text}` is not a `!` entry: a relative path of names, with no `*`"),
                (false, _) => format!("`{text}` is not a member pattern: relative path segments, each a name or `*`"),
            };
            self.read
                .push(self.read.error("SR1011", span, message, "invalid pattern"));
        }
        patterns
    }

    /// The entries of `table` whose keys are in `allowed`. Reports each other key as SR1002.
    fn entries(
        &mut self,
        table: &'d Table<'a>,
        allowed: &[ManifestKey],
        context: &str,
    ) -> Vec<(&'d Key<'a>, &'d Node<'a>)> {
        let (kept, unknown): (Vec<_>, Vec<_>) =
            (self.read.document.entries(table)).partition(|(key, _)| has(allowed, &key.name));
        for (key, _) in unknown {
            let mut error = self.read.error(
                "SR1002",
                key.span,
                format!("unknown key `{}` in {context}", key.name),
                "unknown key",
            );
            if allowed == CLASS && has(&PROFILE[4..7], &key.name) {
                let help = format!(
                    "set `{}` in the profile table, because it applies to each unit of a target",
                    key.name
                );
                error = error.help(help);
            } else if let Some(suggestion) = closest(&key.name, allowed.iter().map(|known| known.name)) {
                error = error.help(format!("did you mean `{suggestion}`?"));
            } else if allowed == REQUIREMENT && has(DEP, &key.name) {
                error = error.help(
                    "put features and the other use keys where the dependency is used, because this table holds only a version and a source",
                );
            }
            self.read.push(error);
        }
        kept
    }

    /// `[toolchain] channel`: a release, `stable`, `beta`, `nightly`, or `nightly-YYYY-MM-DD`. A release names its patch,
    /// or not, as rustup reads it: `1.92` is the newest patch release of 1.92.
    fn channel(&mut self, text: &str, span: Span) -> bool {
        if valid_channel(text) {
            return true;
        }
        let message = format!(
            "`{text}` is not a release (\"1.92.0\" or \"1.92\"), `stable`, `beta`, `nightly`, or `nightly-YYYY-MM-DD`"
        );
        let error = self.read.error("SR1003", span, message, "invalid toolchain");
        self.read
            .push(error.help("a lock domain or a `[target]` entry can also name a custom toolchain of `[toolchains]`"));
        false
    }
}

/// Resolve a relative path against the manifest directory. Keep the root of an external directory.
/// An absolute path stays as written.
pub(crate) fn rooted(dir: &Path, path: &str) -> String {
    if Path::new(path).has_root() {
        return path.to_owned();
    }
    crate::sys::fs::slashed(&crate::sys::fs::normal(&dir.join(path)))
}

/// Whether `path` is a path below the root of segments of `members`: each a name, and with `glob` also
/// `*`.
pub(super) fn relative(path: &str, glob: bool) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && path.split('/').all(|segment| {
            (glob && segment == "*")
                || (!segment.is_empty()
                    && !segment.contains(['*', '?', '[', '\\'])
                    && segment != "."
                    && segment != "..")
        })
}

/// Each reader accepts the same member patterns. Only `workspace.members` can position a root package.
pub(super) fn entry(text: &str, root_package: bool) -> bool {
    match text.strip_prefix('!') {
        Some(path) => relative(path, false),
        None => root_package && text == "." || relative(text, true),
    }
}

/// The path from the directory `from` to the directory `to`, both relative to the root, with `/`.
pub(crate) fn between(from: &str, to: &Path) -> String {
    let from: Vec<&str> = from.split('/').filter(|part| !part.is_empty()).collect();
    let to: Vec<String> = (to.components())
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(a, b)| **a == b.as_str() && **a != "..")
        .count();
    let up = std::iter::repeat_n("..".to_owned(), from.len() - common);
    let path: Vec<String> = up.chain(to.into_iter().skip(common)).collect();
    match path.is_empty() {
        true => ".".to_owned(),
        false => path.join("/"),
    }
}

/// A release or channel that the project can select for a build.
pub(crate) fn valid_channel(text: &str) -> bool {
    if dated(text) || moving(text) {
        return true;
    }
    let mut parts = text.split('.');
    matches!(parts.clone().count(), 2 | 3)
        && parts.all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether the release of `channel` changes with time. The lock holds one release of it.
pub(crate) fn moving(channel: &str) -> bool {
    matches!(channel, "stable" | "beta" | "nightly")
}

/// Whether `text` is a dated nightly channel, `nightly-YYYY-MM-DD`.
fn dated(text: &str) -> bool {
    text.strip_prefix("nightly-").is_some_and(|date| {
        date.len() == 10
            && date.bytes().enumerate().all(|(index, byte)| match index {
                4 | 7 => byte == b'-',
                _ => byte.is_ascii_digit(),
            })
    })
}

/// Parse one runtime fixture binding from the manifest or the command line.
pub(crate) fn fixture(value: &str) -> Option<(&str, &str)> {
    let (name, target) = value.split_once('=')?;
    let (package, bin) = target.split_once('/')?;
    (!reserved(name) && is_name(package) && read::is_crate_name(bin, false)).then_some((name, target))
}

/// Whether subrosa controls the variable `name` for an action or a program ([`interface`]), also as a name of its own
/// `SUBROSA_*` namespace, or no host can hold it. Windows reads a name in any case, so the check does too.
fn reserved(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    !crate::sys::process::variable_name(name) || upper.starts_with("SUBROSA_") || interface(&upper)
}

/// Whether `name` is a name of the build interface of Cargo, of the `DEP_*` namespace, or a host variable that subrosa
/// sets. Clippy gets no `CLIPPY_ARGS`, because its lints come from `[lints]` alone.
pub(crate) fn interface(name: &str) -> bool {
    const SET: &[&str] = &[
        "CLIPPY_ARGS",
        "CLIPPY_CONF_DIR",
        "DEBUG",
        "HOST",
        "MAKEFLAGS",
        "NUM_JOBS",
        "OPT_LEVEL",
        "OUT_DIR",
        "PATH",
        "PROFILE",
        "RUSTC",
        "RUSTC_LINKER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTC_WRAPPER",
        "RUSTDOC",
        "RUSTDOCFLAGS",
        "RUSTFLAGS",
        "RUSTFMT",
        "RUSTUP_TOOLCHAIN",
        "RUST_BUILD_FACTS",
        "TARGET",
        "TEMP",
        "TMP",
        "TMPDIR",
    ];
    name.starts_with("CARGO") && !matches!(name, "CARGO_WORKSPACE_DIR" | "CARGO_WORKSPACE_ROOT_DIR")
        || name.starts_with("DEP_")
        || SET.contains(&name)
}

/// Whether the path `text` names a file or a directory below the root: a name or more, with no `.`, `..`, or root.
fn below(text: &str) -> bool {
    !text.is_empty()
        && Path::new(text)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

/// The texts of spanned entries.
pub(super) fn texts(items: Vec<(String, Span)>) -> Vec<String> {
    items.into_iter().map(|(text, _)| text).collect()
}

/// The symbols of `items`, without their spans.
///
/// # Errors
///
/// The names cannot take a new name.
pub(super) fn syms(names: &mut Interner, items: &[(String, Span)]) -> io::Result<Vec<Sym>> {
    items.iter().map(|(text, _)| names.intern_str(text)).collect()
}

/// The JSON schema of `subrosa.toml` (draft 07), from the key tables of this module. Each table that the
/// strict parse closes is closed, so an editor reports an unknown key where subrosa does. The parse checks each value. Each
/// key of `TOP` names its shape here, so a new key fails until it has one.
pub(crate) fn schema() -> String {
    let mut w = Writer::new();
    w.object_start();
    w.key("$schema");
    w.string("http://json-schema.org/draft-07/schema#");
    w.key("title");
    w.string(crate::MANIFEST);
    w.key("description");
    w.string("The manifest of a project of subrosa");
    w.key("definitions");
    w.object_start();
    for (name, keys) in [("deps", DEP), ("shared", SHARED)] {
        w.key(name);
        map(&mut w, |w| {
            // A version, `true`, a list of features or of entries for each platform, or a table of the entry.
            w.object_start();
            w.key("anyOf");
            w.array_start();
            w.raw(r#"{"type":["string","boolean","array"]}"#);
            object(w, keys, |_, _| false);
            w.array_end();
            w.object_end();
            true
        });
    }
    w.object_end();
    fields(&mut w, TOP, |w, key| match key {
        "package" => object(w, PACKAGE, |_, _| false),
        "workspace" => object(w, WORKSPACE, |w, key| deps(w, key, "shared")),
        "domains" => map(w, |w| object(w, DOMAIN, |w, key| deps(w, key, "shared"))),
        "tools" => map(w, |w| {
            w.object_start();
            w.key("anyOf");
            w.array_start();
            w.raw(r#"{"type":"string"}"#);
            object(w, TOOL_REQUIREMENT, |_, _| false);
            w.array_end();
            w.object_end();
            true
        }),
        "deps" | "test-deps" | "build-deps" => reference(w, "deps"),
        "crates" => map(w, |w| object(w, CRATE, |w, key| deps(w, key, "deps"))),
        "profile" => map(w, |w| {
            object(w, PROFILE, |w, key| match key {
                "deps" | "host" => object(w, CLASS, |_, _| false),
                "packages" => map(w, |w| object(w, CLASS, |_, _| false)),
                _ => false,
            })
        }),
        "tasks" => map(w, |w| object(w, TASK, |_, _| false)),
        "target" => map(w, |w| object(w, TARGET, |_, _| false)),
        "toolchain" => object(w, TOOLCHAIN, |_, _| false),
        "toolchains" => map(w, |w| {
            object(w, CUSTOM, |w, key| {
                key == "archives" && map(w, |w| object(w, ARCHIVE, |_, _| false))
            })
        }),
        "format" => object(w, FORMAT, |_, _| false),
        "registries" => map(w, |w| object(w, REGISTRY, |_, _| false)),
        "vendor" => object(w, VENDOR, |_, _| false),
        "policy" => object(w, POLICY, |w, key| match key {
            "allow" => object(w, RULES, |w, rule| {
                let at = ALLOW.iter().position(|allowed| *allowed == rule).unwrap_or_default();
                w.object_start();
                w.key("type");
                w.string("array");
                w.key("items");
                object(w, ALLOW_KEYS[at], |_, _| false);
                w.object_end();
                true
            }),
            _ => false,
        }),
        "test" => object(w, TEST, |w, key| match key {
            "groups" => map(w, |w| object(w, GROUP, |_, _| false)),
            _ => false,
        }),
        // These keys hold values that the parse checks, with no closed table of keys.
        "default-target" => {
            w.raw(r#"{"type":"string"}"#);
            true
        }
        "subrosa-version" | "features" | "feature-groups" | "cfg" | "lints" | "env" => false,
        "patch" => map(w, |w| object(w, PATCH, |_, _| false)),
        #[expect(
            clippy::unreachable,
            reason = "a key of `TOP` with no shape fails `sr debug schema` and its test"
        )]
        key => unreachable!("the schema gives no shape to the key `{key}` of `TOP`"),
    });
    w.object_end();
    w.finish()
}

/// Writes the closed object of `keys`. `nested` writes the schema of a key that holds a table and gives `true`. Each
/// other key takes any value. Gives `true`.
fn object(w: &mut Writer, keys: &[ManifestKey], nested: impl Fn(&mut Writer, &str) -> bool) -> bool {
    w.object_start();
    fields(w, keys, nested);
    w.object_end();
    true
}

/// The members of the closed object of `keys`, as [`object`] writes them.
fn fields(w: &mut Writer, keys: &[ManifestKey], nested: impl Fn(&mut Writer, &str) -> bool) {
    w.key("type");
    w.string("object");
    w.key("additionalProperties");
    w.bool(false);
    w.key("properties");
    w.object_start();
    for key in keys {
        w.key(key.name);
        if !nested(w, key.name) {
            w.raw("{}");
        }
    }
    w.object_end();
}

/// Writes an object of names, each with the schema that `value` writes. Gives `true`.
fn map(w: &mut Writer, value: impl FnOnce(&mut Writer) -> bool) -> bool {
    w.object_start();
    w.key("type");
    w.string("object");
    w.key("additionalProperties");
    value(w);
    w.object_end();
    true
}

/// For the key `deps` of a table, writes a reference to the definition `name` and gives `true`. Gives `false` for each
/// other key.
fn deps(w: &mut Writer, key: &str, name: &str) -> bool {
    key == "deps" && reference(w, name)
}

/// Writes a reference to the definition `name`. Gives `true`.
fn reference(w: &mut Writer, name: &str) -> bool {
    w.raw(&format!(r##"{{"$ref":"#/definitions/{name}"}}"##));
    true
}
