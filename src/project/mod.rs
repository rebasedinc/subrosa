//! The project model: native `subrosa.toml` manifests lowered into records.
//!
//! [`load`] finds the root from a start directory and reads each manifest. It
//! applies the workspace defaults. It resolves each dependency name to exactly
//! one target. The target is a crate of the same package, a workspace member,
//! or a requirement in the domain of the package. `manifest` checks the grammar
//! and each rule. The manifests of the project are `subrosa.toml` only. `cargo`
//! reads the `Cargo.toml` of a dependency package (`Dependency`), and discovery
//! stops with SR1010 at a `Cargo.toml` that is nearer than each `subrosa.toml`.

mod cargo;
pub(crate) use cargo::{
    CargoId, Dependency, DependencyWorkspace, Unread, check_cfg, git_workspace, package_paths, published, stored,
};
pub mod config;
mod discover;
pub(crate) mod fmt;
pub(crate) mod import;
pub(crate) use import::ProgramProfile;
#[cfg(feature = "editor")]
pub(crate) mod lint;
mod manifest;
mod modules;
pub(crate) use modules::mergeable;
mod persist;
mod read;
pub(crate) mod rustflags;
mod selector;
pub mod supply;
pub(crate) use selector::glob;
mod trybuild;

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) use discover::{
    CLIPPY, CargoForm, CargoRoot, CargoTarget, Inside, Layout, Membership, RUSTFMT, Shape, bang_entry, cargo_order,
    cargo_project, display, inside, lexical, names_member, takes,
};
use discover::{Discover, Globbed, Members};
pub(crate) use discover::{FormatSettings, buffer_settings, format_settings};
pub(crate) use manifest::{
    BUILTIN_PROFILES, DEBUG, DUPLICATES, LTO, ManifestKey, OPT_LEVEL, PACKAGE_POLICY, PANIC, REQUIRED, ROOT_ONLY,
    SPLIT_DEBUGINFO, TABLES, THIRD_PARTY, TOP, between, fixture, interface, moving, rooted, schema, valid_channel,
};
use manifest::{CrateDecl, Draft, Fields, PackageDraft, Role, Use, syms};
pub(crate) use read::{is_crate_name, is_name, refused};
pub(crate) use rustflags::{
    GLOBAL_CFG, backend, cfgs, custom_link, custom_msvc_link, global, homes, link_options, remaps, searches,
    selects_linker, split_debug,
};
pub(crate) use selector::DOCTEST;
pub use selector::{Selector, TestIdentity};

use crate::{
    diagnostic::{Diagnostic, closest},
    digest::{self, B3, Encoder},
    engine::{
        Cx, Encoded, Engine, Failure, Kind, Query, Reads, Value,
        inputs::{
            self, Digest, DirEntries, Drift, Env, EnvOs, Executable, FileDigest, PathKind, Probe, RealPath, Rewritten,
            Rights, Tree, Variables, Written, followed,
        },
        resource,
    },
    format::{
        cfg::{Condition, Predicate, declaration, setting},
        json,
        semver::{Bucket, Version, VersionReq},
        toml::Span,
    },
    model::{
        self, Interner, Names, Sym,
        hash::{FastMap, FastSet},
    },
    sys::{
        fs::{EntryKind, Paths, slashed},
        rt,
    },
    toolchain,
};

/// A loaded project: every package with its dependencies resolved.
#[derive(Clone, Debug)]
pub struct Project {
    /// The names that its values hold as symbols.
    pub names: Arc<Names>,
    /// The root directory: the workspace root, or a lone package's directory.
    pub root: PathBuf,
    /// Every package, the root package (if any) first, then members in path order. A state-file package keeps its
    /// encoding until a reader decodes it. A reader that renders packages individually holds only one decoded
    /// package.
    pub packages: Vec<Encoded<Package>>,
    /// Resolution domains. Index 0 is the default.
    pub domains: Vec<Domain>,
    /// The domain of each package, as an index into `domains`, in the order of `packages`.
    pub package_domains: Vec<usize>,
    /// What only the root manifest declares.
    pub settings: Settings,
}

/// The directory of each member of the project at `root`, relative to it. A trial takes them from its Cargo workspace, with
/// no lowering.
pub(crate) async fn member_dirs(cx: &mut impl Reads, root: &Root) -> Result<Vec<PathBuf>, Failure> {
    if root.trial.is_none() {
        let outline = cx.get::<Load>(root).await?;
        return Ok(outline.packages.iter().map(Path::to_path_buf).collect());
    }
    let cargo = cx.get::<import::CargoMembership>(&root.dir.to_path_buf()).await?;
    Ok((cargo.members.iter())
        .map(|member| PathBuf::from(&member.dir))
        .collect())
}

/// The package of the member in `dir` of the project at `root`. A trial takes it from its `Cargo.toml`, with no lowering.
pub(crate) async fn member(cx: &mut impl Reads, root: &Root, dir: &Path) -> Result<Value<Package>, Failure> {
    if root.trial.is_none() {
        return cx.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await;
    }
    cx.get::<import::CargoMember>(&(root.dir.to_path_buf(), slashed(dir), None))
        .await
}

/// The deepest member that contains `path`. Each caller supplies its own view of the member directories.
pub(crate) fn owner<'a, T>(members: impl Iterator<Item = (&'a Path, T)>, path: &Path) -> Option<T> {
    members
        .filter(|(dir, _)| path.starts_with(dir))
        .max_by_key(|(dir, _)| dir.components().count())
        .map(|(_, member)| member)
}

impl Project {
    /// The index of the package whose directory holds `dir`, relative to the root: the deepest one, so a member below
    /// another member wins. The root package holds each directory that no member holds. `None` when no package holds
    /// it.
    ///
    /// # Errors
    ///
    /// A package that does not decode.
    pub fn member_of(&self, dir: &Path) -> Result<Option<usize>, Failure> {
        let mut found = None;
        for (index, package) in self.packages.iter().enumerate() {
            let package = package.decode()?;
            let depth = package.dir.components().count();
            if dir.starts_with(&package.dir) && found.is_none_or(|(_, deepest)| depth > deepest) {
                found = Some((index, depth));
            }
        }
        Ok(found.map(|(index, _)| index))
    }

    /// The name of the member whose directory holds `dir`, relative to the root, below the root. `None` at the root and
    /// in each directory that only the root package holds.
    ///
    /// # Errors
    ///
    /// A package that does not decode.
    pub(crate) fn member_at(&self, dir: &Path) -> Result<Option<String>, Failure> {
        let Some(index) = self.member_of(dir)? else {
            return Ok(None);
        };
        let package = self.packages[index].decode()?;
        Ok((!package.dir.as_os_str().is_empty()).then(|| self.names.read().text(package.name).to_owned()))
    }
}

/// One lock and one dependency policy.
#[derive(Clone, Debug, Default)]
pub struct Domain {
    /// The directory of an independent workspace. Its path dependencies resolve in the caller's domain.
    pub root: Option<String>,
    /// `default` for the workspace's own, otherwise the `[domains.<name>]` name.
    pub name: String,
    /// The channel or the custom toolchain of its own compiler. `None` for the compiler of the project.
    pub toolchain: Option<String>,
    /// The target of its members. `None` for the target of the command.
    pub target: Option<String>,
    /// The profile of its programs. `None` for the profile of the command.
    pub profile: Option<String>,
    /// Its shared requirements: `[workspace.deps]`, or the domain's `deps`.
    pub requirements: Vec<Requirement>,
}

impl Domain {
    /// The Cargo lock that supplies this domain's original source selection.
    pub(crate) fn cargo_lock(&self) -> String {
        display(Path::new(self.root.as_deref().unwrap_or_default()), "Cargo.lock")
    }
}

/// A dependency's requirement and source, as written in one manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requirement {
    /// The package name.
    pub name: Sym,
    /// The version requirement. A git or a path source keeps the one that it writes, which Cargo checks against the
    /// package of the source and publishes in place of the source.
    pub version: Option<VersionReq>,
    /// Where the package comes from.
    pub source: Source,
    /// Whether a shared table wrote it: `[workspace.deps]`, or the `deps` of a domain.
    pub shared: bool,
    /// The features that a shared table writes with it, which each use takes.
    pub features: Vec<Sym>,
    /// `default-features` as a shared table writes it, which each use takes unless the use writes its own.
    pub default_features: Option<bool>,
}

/// Where a package comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// A registry, by name. Each copy shares the name.
    Registry(Arc<str>),
    /// A git repository at one reference.
    Git {
        /// The repository URL.
        url: String,
        /// The reference to check out.
        reference: GitRef,
    },
    /// A directory relative to the root, or an absolute one. A manifest writes it relative to itself. It has no `.`
    /// segment, and a `..` segment only at its start.
    Path(String),
}

impl Source {
    /// Give a relative path through a parent one name from the workspace root.
    fn normalize_path(&mut self, root: &Path) {
        if let Self::Path(path) = self
            && Path::new(path).starts_with("..")
        {
            let dir = crate::sys::fs::normal(&root.join(&*path));
            *path = slashed(&crate::sys::fs::relative(root, &dir));
        }
    }

    pub(crate) fn is_crates_io(&self) -> bool {
        matches!(self, Self::Registry(id) if &**id == crate::source::CRATES_IO)
    }
}

/// A git reference.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GitRef {
    /// A commit.
    Rev(String),
    /// A tag.
    Tag(String),
    /// A branch.
    Branch(String),
}

/// A package with its effective values.
#[derive(Clone, Debug)]
pub struct Package {
    /// Its name.
    pub name: Sym,
    /// Its directory, relative to the root.
    pub dir: PathBuf,
    /// The generators of this package.
    pub(crate) generators: Vec<Generator>,
    /// `links`: the native library that its build script links. One package of a domain at most.
    pub links: Option<Sym>,
    /// `default-run`: the binary that `sr run` runs when the request names none.
    pub default_run: Option<Sym>,
    /// Required when publishable.
    pub version: Option<Box<Version>>,
    /// Registries that can receive the package. An empty list means private. `None` permits any registry.
    pub publish: Option<Vec<String>>,
    /// The Rust edition.
    pub edition: Edition,
    /// The oldest Rust release it supports (`rust-version`).
    pub rust_version: Option<String>,
    /// SPDX license expression.
    pub license: Option<String>,
    /// One-line description.
    pub description: Option<String>,
    /// Source repository URL.
    pub repository: Option<String>,
    /// The URL of its home page.
    pub homepage: Option<String>,
    /// The URL of its documentation.
    pub documentation: Option<String>,
    /// The keywords of its page on a registry.
    pub keywords: Vec<String>,
    /// The category slugs of its page on a registry.
    pub categories: Vec<String>,
    /// The patterns of `include` of the file selection of `sr package`.
    pub include: Vec<String>,
    /// The patterns of `exclude` of the file selection of `sr package`.
    pub exclude: Vec<String>,
    /// The readme file, relative to its directory, as Cargo resolves it (`CARGO_PKG_README`).
    pub readme: Option<String>,
    /// The file of its license text, relative to its directory.
    pub license_file: Option<String>,
    /// `[package.metadata]` as JSON. subrosa reads only the table of docs.rs (`Package::page`).
    pub metadata: Option<String>,
    /// Its crates, discovered and declared.
    pub crates: Vec<Crate>,
    /// Its dependencies, each resolved.
    pub deps: Vec<Dep>,
    /// `[features]`, in source order.
    pub features: Vec<Feature>,
    /// Named groups of features that cannot share one build context.
    pub feature_groups: Vec<(Sym, Vec<Sym>)>,
    /// `[cfg]`: the custom cfgs it declares.
    pub cfgs: Vec<Cfg>,
    /// Its own `[lints]` entries, which override the root's by name.
    pub lints: Vec<Lint>,
    /// Whether it takes no lint of the root: `[lints] workspace = false`.
    pub apart: bool,
    /// Which feature contexts CI verifies.
    pub feature_policy: Option<FeaturePolicy>,
    /// In which feature contexts CI also runs the tests.
    pub test_policy: Option<FeaturePolicy>,
    /// `[policy.targets]`: which feature contexts CI verifies on each target, or for `*` on each target that no other
    /// entry names. A target with no entry takes the default features.
    pub target_policy: Vec<(String, FeaturePolicy)>,
    /// Each test of its crates that a `ui` crate replaces. `sr export` reads it: a `ui`
    /// crate that replaces a test gets no SR3012 line, because `cargo test` runs the test that it replaces.
    pub replaced: Vec<Replaced>,
    /// Each conventional crate file, and each file that a pattern of a `ui` crate takes, whose name is not UTF-8,
    /// relative to its directory, with the `ui` crate of a case. No crate takes it, as Cargo and trybuild take none, and
    /// each build warns of it (SR5067).
    pub skipped: Vec<(PathBuf, Option<String>)>,
}

/// A Rust edition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Edition {
    /// 2015.
    E2015,
    /// 2018.
    E2018,
    /// 2021.
    E2021,
    /// 2024, the native baseline when none is written.
    E2024,
}

impl Edition {
    /// Each edition, oldest first. The state file stores an edition as its index here.
    pub(crate) const ALL: [Self; 4] = [Self::E2015, Self::E2018, Self::E2021, Self::E2024];

    /// The text of the edition in a manifest.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::E2015 => "2015",
            Self::E2018 => "2018",
            Self::E2021 => "2021",
            Self::E2024 => "2024",
        }
    }

    /// The edition that a manifest writes as `text`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|edition| edition.as_str() == text)
    }

    /// The first Rust release that reads the edition, as Cargo checks it against `rust-version`. `None` for 2015.
    pub(crate) fn first(self) -> Option<&'static str> {
        match self {
            Self::E2015 => None,
            Self::E2018 => Some("1.31"),
            Self::E2021 => Some("1.56"),
            Self::E2024 => Some("1.85"),
        }
    }
}

pub(crate) fn syntax(edition: Edition) -> rsc_syntax::Edition {
    match edition {
        Edition::E2015 => rsc_syntax::Edition::E2015,
        Edition::E2018 => rsc_syntax::Edition::E2018,
        Edition::E2021 => rsc_syntax::Edition::E2021,
        Edition::E2024 => rsc_syntax::Edition::E2024,
    }
}

pub(crate) fn syntax_reason(reason: rsc_syntax::ParseError) -> String {
    use rsc_syntax::ParseError;
    match reason {
        ParseError::Lexical(rsc_syntax::Error::InvalidUtf8) => "the source is not UTF-8".to_owned(),
        ParseError::Lexical(_) => "invalid Rust token".to_owned(),
        ParseError::Expected(item) => format!("expected {item}"),
        ParseError::Delimiter => "unmatched delimiter".to_owned(),
        ParseError::DepthLimit | ParseError::SizeLimit => "the source exceeds a parser limit".to_owned(),
        ParseError::RequiresFeature(name) => format!("this syntax requires `{name}`"),
    }
}

/// Format a tree, which leaves the memory before the layout starts. The warning SR9004 names each item that keeps its
/// text, because it has no correct layout. The error is SR8201, or SR9004 when such a row is in no item. Each label
/// names the bytes of the source.
pub(crate) fn format_tree(
    tree: rsc_syntax::SyntaxTree<'_>,
    options: rsc_fmt::Options,
) -> Result<(std::borrow::Cow<'_, [u8]>, Vec<Diagnostic>), Diagnostic> {
    use rsc_fmt::FormatError::{Changed, Syntax, Unqualified};
    let source = tree.source();
    let reason = |error| match error {
        Syntax(d) => ("SR8201", d.range, syntax_reason(d.reason)),
        Unqualified(range) if range.len() == source.len() => {
            let reason = "the native formatter has no layout for this source";
            ("SR8201", range, reason.to_owned())
        }
        Unqualified(row) => {
            let reason = "the native formatter has no stable layout for the item of this row";
            ("SR9004", row, reason.to_owned())
        }
        Changed(row) => {
            let reason = "the new layout would change the program in this row";
            ("SR9004", row, reason.to_owned())
        }
    };
    let layout = rsc_fmt::format(tree, options).map_err(|error| {
        let (code, range, reason) = reason(error);
        Diagnostic::error(code, reason.as_str()).label(range, reason)
    })?;
    let kept = (layout.kept.into_iter().map(reason)).map(|(code, range, reason)| {
        Diagnostic::warning(code, reason.as_str())
            .label(range, reason)
            .help("put `#[rustfmt::skip]` on this item to keep its text without this warning")
    });
    Ok((layout.text, kept.collect()))
}

/// A unit of compilation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crate {
    /// Its name.
    pub name: Sym,
    /// What rustc builds.
    pub kind: CrateKind,
    /// The Rust output types of a library or example. An empty list takes the default of its kind.
    pub(crate) crate_types: CrateTypes,
    /// The root source file, relative to the package directory.
    pub path: Sym,
    /// Its edition.
    pub edition: Edition,
    /// Found by the directory conventions rather than declared.
    pub discovered: bool,
    /// Whether libtest's harness is linked: tests by default, benches only when
    /// declared (stable benches bring their own), other kinds never.
    pub harness: bool,
    /// Features of the package that this crate needs. It builds only where they
    /// are on.
    pub requires: Vec<Sym>,
    /// Whether `sr test` runs it: the unit tests of a library or a binary, or a test crate.
    pub test: bool,
    /// Whether `sr test` runs the doctests of a library.
    pub doctest: bool,
    /// Whether `sr doc` documents it: a library of each library kind, or a binary, with no `doc = false`.
    pub doc: bool,
    /// The `ui` crate that declares it, for a compile-fail or a pass case.
    pub set: Option<Sym>,
    /// Where a case exists: the `when` of its set and of its pattern.
    pub when: Option<Condition>,
    /// Where a case is ignored: the `ignore` of its set.
    pub ignore: Option<Condition>,
}

impl Crate {
    /// Whether Cargo can run doctests for the products of this crate.
    fn doctests(&self) -> bool {
        self.kind.doctests() && (self.kind != CrateKind::Lib || self.crate_types.rust_archive(self.kind))
    }

    /// Whether it can hold a test of libtest that a `ui` crate replaces: a library, a binary, or a test crate with the
    /// libtest harness.
    pub(crate) fn libtest(&self) -> bool {
        self.kind.rust_library() || self.kind == CrateKind::Bin || (self.kind == CrateKind::Test && self.harness)
    }
}

/// The set of a `ui` crate: one `TestCases` of trybuild. Each entry of `fail` and `pass` is a
/// pattern, with its `when`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseSet {
    /// The patterns of the compile-fail cases.
    pub fail: Vec<(String, Option<Predicate>)>,
    /// The patterns of the pass cases.
    pub pass: Vec<(String, Option<Predicate>)>,
    /// The features that the set needs, sorted.
    pub requires: Vec<String>,
    /// Where the cases of the set exist.
    pub when: Option<Predicate>,
    /// Where they are ignored.
    pub ignore: Option<Predicate>,
}

/// A test of libtest that a `ui` crate replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    /// The `ui` crate.
    pub ui: Sym,
    /// The name of the crate of the test. The test is a test of the one crate of this name whose root file holds it.
    pub krate: Sym,
    /// The name of the test, as libtest lists it.
    pub test: String,
    /// The set of the `ui` crate.
    pub set: CaseSet,
}

/// The Rust output types that a target requests, in declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CrateTypes(pub(crate) Vec<&'static str>);

impl CrateTypes {
    /// The output types that rustc accepts in a manifest.
    pub(crate) const NAMES: [&'static str; 7] = ["bin", "lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"];

    /// The products that downstream Rust crates can use from one ordinary library target.
    pub(crate) const RUST: [&'static str; 3] = ["lib", "rlib", "dylib"];

    /// Whether an ordinary Rust library can produce every requested output.
    pub(crate) fn rust_only(&self) -> bool {
        self.0.iter().all(|kind| Self::RUST.contains(kind))
    }

    /// The requested output types, or the default of the target kind.
    pub(crate) fn of(&self, kind: CrateKind) -> impl Iterator<Item = &'static str> + '_ {
        self.0.iter().copied().chain(self.0.is_empty().then(|| kind.cargo().1))
    }

    /// Whether rustc writes a Rust library archive for this target.
    pub(crate) fn rust_archive(&self, kind: CrateKind) -> bool {
        self.of(kind).any(|word| matches!(word, "lib" | "rlib"))
    }

    /// Whether the target emits this Rust output type.
    pub(crate) fn has(&self, kind: CrateKind, output: &str) -> bool {
        self.of(kind).any(|word| word == output)
    }
}

/// What a crate builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CrateKind {
    /// A library.
    Lib,
    /// An executable.
    Bin,
    /// A procedural macro library.
    ProcMacro,
    /// A C-compatible dynamic library.
    Cdylib,
    /// A C-compatible static library.
    Staticlib,
    /// An integration test.
    Test,
    /// A benchmark.
    Bench,
    /// An example.
    Example,
    /// A build script.
    Build,
    /// A compile-fail case of a `ui` set: it must not compile, and its file `<case>.stderr` holds its diagnostics.
    Ui,
    /// A fuzz target: a binary whose `main` libFuzzer gives, with its inputs in `corpus/<crate>/`.
    Fuzz,
}

impl CrateKind {
    /// Each kind. The state file stores a kind as its index here.
    pub(crate) const ALL: [Self; 11] = [
        Self::Lib,
        Self::Bin,
        Self::ProcMacro,
        Self::Cdylib,
        Self::Staticlib,
        Self::Test,
        Self::Bench,
        Self::Example,
        Self::Build,
        Self::Ui,
        Self::Fuzz,
    ];

    /// Whether `sr test` runs a crate of this kind by default: the unit tests of a binary or of the library
    /// of the package, a test crate, and a compile-fail case. The library can have each library kind, as a Cargo `[lib]`
    /// of each crate type has unit tests. `test = false` keeps one out.
    pub(crate) const fn tests(self) -> bool {
        matches!(
            self,
            Self::Lib | Self::ProcMacro | Self::Cdylib | Self::Staticlib | Self::Bin | Self::Test | Self::Ui
        )
    }

    /// Whether a crate of this kind takes `test`: each kind that `sr test` runs by default, a bench, and an
    /// example. `test = true` brings a bench or an example in, as in Cargo.
    pub(crate) const fn testable(self) -> bool {
        self.tests() || matches!(self, Self::Bench | Self::Example)
    }

    /// Whether a crate of this kind is a test root, which builds in the dev scope: a test, a bench, an example, a
    /// compile-fail case, or a fuzz target.
    pub(crate) const fn dev(self) -> bool {
        matches!(self, Self::Test | Self::Bench | Self::Example | Self::Ui | Self::Fuzz)
    }

    /// Whether a crate of this kind has doctests, which `doctest = false` keeps out of `sr test`.
    pub(crate) const fn doctests(self) -> bool {
        matches!(self, Self::Lib | Self::ProcMacro)
    }

    /// Whether `sr doc` documents a crate of this kind, which `doc = false` keeps out: a binary, or the
    /// library of the package. The library can have each library kind, as Cargo documents a `[lib]` of each crate type.
    pub(crate) const fn documented(self) -> bool {
        matches!(
            self,
            Self::Lib | Self::ProcMacro | Self::Cdylib | Self::Staticlib | Self::Bin
        )
    }

    /// The text of the kind in a manifest.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Lib => "lib",
            Self::Bin => "bin",
            Self::ProcMacro => "proc-macro",
            Self::Cdylib => "cdylib",
            Self::Staticlib => "staticlib",
            Self::Test => "test",
            Self::Bench => "bench",
            Self::Example => "example",
            Self::Build => "build",
            Self::Ui => "ui",
            Self::Fuzz => "fuzz",
        }
    }

    /// The kind that a manifest writes as `text`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    /// The target kind and the crate type of Cargo for a crate of this kind.
    pub(crate) fn cargo(self) -> (&'static str, &'static str) {
        match self {
            Self::Lib => ("lib", "lib"),
            Self::ProcMacro => ("proc-macro", "proc-macro"),
            Self::Cdylib => ("cdylib", "cdylib"),
            Self::Staticlib => ("staticlib", "staticlib"),
            Self::Bin | Self::Fuzz => ("bin", "bin"),
            Self::Example => ("example", "bin"),
            Self::Test | Self::Ui => ("test", "bin"),
            Self::Bench => ("bench", "bin"),
            Self::Build => ("custom-build", "bin"),
        }
    }

    /// Whether another crate can use this library in a Rust dependency.
    pub(crate) const fn rust_library(self) -> bool {
        matches!(self, Self::Lib | Self::ProcMacro)
    }

    /// Whether this is a library kind. The library kinds of a package build from one root.
    pub(crate) fn is_library(self) -> bool {
        matches!(self, Self::Lib | Self::ProcMacro | Self::Cdylib | Self::Staticlib)
    }

    /// Whether a target of this kind can be a crate of kind `other`: the same kind, or two library kinds.
    pub(crate) fn matches(self, other: Self) -> bool {
        self == other || (self.is_library() && other.is_library())
    }
}

/// A resolved dependency edge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dep {
    /// The name the code uses.
    pub name: Sym,
    /// Which table declared it.
    pub class: DepClass,
    /// The crate whose own `deps` declared it, as an index into
    /// [`Package::crates`]. `None` for package-wide tables.
    pub krate: Option<u32>,
    /// What it names.
    pub target: Target,
    /// How it is used. `None` for the default use, which most dependencies have: see [`Dep::spec`].
    pub spec: Option<Box<DepSpec>>,
}

impl Dep {
    /// How it is used.
    #[must_use]
    pub fn spec(&self) -> &DepSpec {
        self.spec.as_deref().unwrap_or(&DEFAULT_SPEC)
    }
}

/// The use of a dependency that writes nothing but its name.
static DEFAULT_SPEC: DepSpec = DepSpec {
    member_version: None,
    features: Vec::new(),
    default_features: true,
    optional: false,
    public: false,
    when: None,
    cfg: Vec::new(),
    files: Vec::new(),
    artifact: None,
};

/// The table a dependency came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DepClass {
    /// `[deps]` and a crate's own `deps`.
    Normal,
    /// `[test-deps]`.
    Test,
    /// `[build-deps]`.
    Build,
}

impl DepClass {
    /// The name of the dependency table in the manifest.
    #[must_use]
    pub const fn table(self) -> &'static str {
        match self {
            Self::Normal => "deps",
            Self::Test => "test-deps",
            Self::Build => "build-deps",
        }
    }

    pub(crate) fn serves(self, kind: CrateKind, harness: bool) -> bool {
        match self {
            Self::Normal => kind != CrateKind::Build,
            Self::Test => harness || kind.dev(),
            Self::Build => kind == CrateKind::Build,
        }
    }
}

/// What a dependency name resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A crate of the same package, by index.
    Crate(usize),
    /// A workspace member, by package name.
    Member(Sym),
    /// A package outside the workspace: the requirement written with the
    /// dependency, or the shared one it names.
    External(Box<Requirement>),
}

/// How a dependency is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepSpec {
    /// The Cargo version requirement of a member path, when it differs from the native default.
    pub member_version: Option<String>,
    /// Features requested.
    pub features: Vec<Sym>,
    /// Whether the dependency's `default` feature is requested.
    pub default_features: bool,
    /// Enabled only through a `dep:` feature.
    pub optional: bool,
    /// Appears in this package's public API.
    pub public: bool,
    /// The target table that declares the dependency.
    pub when: Option<Box<DependencyTarget>>,
    /// Each `--cfg` passed to the dependency.
    pub cfg: Vec<Sym>,
    /// Named source files and directories that the build script reads from this dependency.
    pub(crate) files: Vec<DependencyFile>,
    /// Built files that this dependency supplies.
    pub artifact: Option<Box<Artifacts>>,
}

/// One input of a build script, relative to the package that the selected edge names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DependencyFile {
    pub(crate) name: String,
    pub(crate) path: String,
}

impl DependencyFile {
    pub(crate) fn new(name: String, path: String) -> Option<Self> {
        let valid = name.starts_with(|c: char| c.is_ascii_uppercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && manifest::relative(&path, false)
            && !path.contains([':', '\0']);
        valid.then_some(Self { name, path })
    }
}

/// The built files of a dependency entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifacts {
    /// The requested kinds, each with an optional crate name.
    pub kinds: Vec<(CrateKind, Option<Sym>)>,
    /// `host`, or a target name. `None` for the target of its domain, else of the consumer.
    pub target: Option<Sym>,
    /// Whether the entry also links its ordinary Rust library.
    pub lib: bool,
}

/// Cargo visits dependencies in the order of the written target keys. Selection uses the parsed condition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DependencyTarget {
    key: String,
    condition: Condition,
}

impl DepSpec {
    /// The condition for this dependency, independent of its spelling.
    pub fn condition(&self) -> Option<&Condition> {
        self.when.as_ref().map(|target| &target.condition)
    }

    pub(crate) fn target_key(&self) -> Option<&str> {
        self.when.as_ref().map(|target| target.key.as_str())
    }

    /// Whether this entry supplies an ordinary Rust dependency.
    pub(crate) fn links(&self) -> bool {
        self.artifact.as_ref().is_none_or(|artifact| artifact.lib)
    }
}

impl Default for DepSpec {
    fn default() -> Self {
        DEFAULT_SPEC.clone()
    }
}

/// The keys of `[package.metadata.docs.rs]` that select the features of the page of a package.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Page {
    pub(crate) features: Vec<String>,
    pub(crate) all_features: bool,
    pub(crate) no_default_features: bool,
}

impl Package {
    /// The features of the page of the package on docs.rs. `None` when its `[package.metadata.docs.rs]` selects none, and
    /// for a value of another type, which docs.rs refuses too.
    pub(crate) fn page(&self) -> Option<Page> {
        let mut reader = read::json_at(self.metadata.as_deref()?, &["docs", "rs"])?;
        (reader.next_event().ok()?? == json::Event::ObjectStart).then_some(())?;
        let mut page = Page::default();
        while let Some(key) = reader.next_key()? {
            match &*key {
                "features" => page.features = reader.next_strings()?,
                "all-features" => page.all_features = reader.next_bool()?,
                "no-default-features" => page.no_default_features = reader.next_bool()?,
                _ => reader.skip_value().ok()?,
            }
        }
        (page != Page::default()).then_some(page)
    }

    /// Whether a check gives the crates of this member to Clippy: the project selects it, or the own `[lints]` name it.
    pub(crate) fn linted(&self, project: bool) -> bool {
        project && !self.apart || self.lints.iter().any(|lint| lint.tool == Some("clippy"))
    }

    /// The features `start` and each entry that they turn on in the package. An implied feature counts as on.
    pub(crate) fn enabled<'n>(
        &self,
        names: &'n Interner,
        start: impl IntoIterator<Item = &'n str>,
    ) -> FastSet<Entry<&'n str>> {
        let mut pending: Vec<_> = start.into_iter().map(Entry::Feature).collect();
        let mut enabled = FastSet::default();
        while let Some(entry) = pending.pop() {
            if enabled.insert(entry)
                && let Entry::Feature(name) = entry
                && let Some(feature) = self.features.iter().find(|feature| names.text(feature.name) == name)
            {
                pending.extend(feature.entries(names).map(|entry| match entry {
                    Entry::Implied(name) => Entry::Feature(name),
                    entry => entry,
                }));
            }
        }
        enabled
    }
}

/// A feature and its declarations. Each `dep:x/f` keeps the activation and the forward together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feature {
    /// Its name.
    pub name: Sym,
    /// What it enables, as written.
    pub enables: Vec<Sym>,
}

impl Feature {
    pub(crate) fn entries<'a>(&self, names: &'a Interner) -> impl Iterator<Item = Entry<&'a str>> {
        self.enables.iter().flat_map(|&text| Entry::expand(names.text(text)))
    }
}

/// One entry of a feature, with native semantics, over names of type `T`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Entry<T> {
    /// `f`: a feature of the same package.
    Feature(T),
    /// `dep:x`: an optional dependency.
    Dep(T),
    /// `x/f`: a feature of the dependency `x` when it applies.
    Weak(T, T),
    /// `x?`: the feature `x` of the same package when the dependency `x` applies. The Cargo lowering writes it for
    /// `x/f`.
    Implied(T),
}

impl<'a> Entry<&'a str> {
    /// The dependency that the declaration activates or names.
    pub(crate) fn dependency(text: &'a str) -> Option<&'a str> {
        match Self::expand(text).next()? {
            Self::Dep(dep) | Self::Implied(dep) | Self::Weak(dep, _) => Some(dep),
            Self::Feature(_) => None,
        }
    }

    /// A strong forward activates the optional dependency and its matching feature where the dependency applies.
    pub(crate) fn expand(text: &'a str) -> impl Iterator<Item = Self> {
        let entries = match text.strip_prefix("dep:").and_then(|item| item.split_once('/')) {
            Some((dep, feature)) => [
                Some(Self::Dep(dep)),
                Some(Self::Weak(dep, feature)),
                Some(Self::Implied(dep)),
            ],
            None => [Some(Self::parse(text)), None, None],
        };
        entries.into_iter().flatten()
    }

    /// The entry that `text` writes.
    #[must_use]
    pub fn parse(text: &'a str) -> Self {
        match (text.strip_prefix("dep:"), text.split_once('/'), text.strip_suffix('?')) {
            (Some(dep), _, _) => Self::Dep(dep),
            (None, Some((dep, feature)), _) => Self::Weak(dep, feature),
            (None, None, Some(dep)) => Self::Implied(dep),
            (None, None, None) => Self::Feature(text),
        }
    }
}

impl Entry<Sym> {
    /// The entry that the interned text `text` writes, with each name interned. It copies the text only for a name
    /// that is new.
    ///
    /// # Errors
    ///
    /// The names cannot take a new name.
    pub fn read(names: &model::Names, text: Sym) -> io::Result<Self> {
        let interner = names.read();
        let entry = Entry::parse(interner.text(text));
        let known = match entry.map(|name| interner.get(name.as_bytes())) {
            Entry::Feature(Some(name)) => Some(Entry::Feature(name)),
            Entry::Dep(Some(dep)) => Some(Entry::Dep(dep)),
            Entry::Weak(Some(dep), Some(feature)) => Some(Entry::Weak(dep, feature)),
            Entry::Implied(Some(dep)) => Some(Entry::Implied(dep)),
            _ => None,
        };
        if let Some(known) = known {
            return Ok(known);
        }
        let entry = entry.map(str::to_owned);
        drop(interner);
        Ok(match entry {
            Entry::Feature(name) => Entry::Feature(names.intern(&name)?),
            Entry::Dep(dep) => Entry::Dep(names.intern(&dep)?),
            Entry::Weak(dep, feature) => Entry::Weak(names.intern(&dep)?, names.intern(&feature)?),
            Entry::Implied(dep) => Entry::Implied(names.intern(&dep)?),
        })
    }
}

impl<T> Entry<T> {
    /// The same entry with each name mapped by `map`.
    pub fn map<U>(self, mut map: impl FnMut(T) -> U) -> Entry<U> {
        match self {
            Self::Feature(name) => Entry::Feature(map(name)),
            Self::Dep(dep) => Entry::Dep(map(dep)),
            Self::Weak(dep, feature) => Entry::Weak(map(dep), map(feature)),
            Self::Implied(dep) => Entry::Implied(map(dep)),
        }
    }
}

/// A declared custom cfg.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cfg {
    /// Its name.
    pub name: Sym,
    /// Allowed values. Empty for a bare cfg.
    pub values: Vec<Sym>,
}

/// A lint level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lint {
    /// `clippy` or `rustdoc`. `None` for rustc.
    pub tool: Option<&'static str>,
    /// The lint or group name.
    pub name: String,
    /// `allow`, `warn`, `deny`, `forbid`, or `force-warn`.
    pub level: &'static str,
    /// Lower priorities apply first.
    pub priority: i64,
}

impl Lint {
    /// Compiler limits act after source directives. Cargo manifest tables cannot express them.
    pub(crate) fn limit(&self) -> bool {
        self.level == "force-warn" || self.cap()
    }

    pub(crate) fn cap(&self) -> bool {
        self.tool.is_none() && self.name == "cap-lints"
    }

    pub(super) fn valid_limit(&self) -> bool {
        self.level != "force-warn"
            || self.tool.is_some()
            || !matches!(self.name.as_str(), "warnings" | "cap-lints")
                && !self.name.starts_with("workspace::")
                && !self.name.starts_with("sr::")
    }

    /// Native policy stays in the manifest. Compiler arguments and Cargo exports take only their own levels.
    fn native(&self) -> bool {
        cfg!(feature = "toolchain")
            && self.tool.is_none()
            && (self.name.starts_with("workspace::") || self.name.starts_with("sr::"))
    }
}

/// Which feature contexts CI verifies for a package, or in which it runs the tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeaturePolicy {
    /// `none`, `default`, `each`, or `all`.
    Mode(&'static str),
    /// Each entry: the features that one context turns on together, or one `mode:<name>` with its contexts.
    List(Vec<Vec<String>>),
}

/// One generator from the manifest. Every output is relative to the private result directory.
/// Only an output under `target/` goes to the workspace after a successful build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Generator {
    pub(crate) name: String,
    pub(crate) run: Vec<String>,
    pub(crate) outputs: Vec<String>,
}

impl Generator {
    /// Whether a compile of the owner consumes a file from this task.
    pub(crate) fn private(&self) -> bool {
        self.outputs.iter().any(|path| !path.starts_with("target/"))
    }

    /// Check the declaration before using it from a manifest or a saved plan.
    pub(crate) fn check(&self) -> Result<(), String> {
        if !read::is_name(&self.name) {
            return Err(format!("invalid task name `{}`", self.name));
        }
        if self.run.first().is_none_or(String::is_empty) || self.run.iter().any(|arg| arg.contains('\0')) {
            return Err(format!("`tasks.{}.run` needs a program and valid arguments", self.name));
        }
        if self.outputs.is_empty() {
            return Err(format!("`tasks.{}.outputs` needs at least one file", self.name));
        }
        for path in &self.outputs {
            if !manifest::relative(path, false) || path.contains([':', '\0']) || path == "target" {
                return Err(format!(
                    "`{path}` is not a relative output file of task `{}`",
                    self.name
                ));
            }
            let Some(file) = path.strip_prefix("target/") else {
                continue;
            };
            let first = file.split('/').next().unwrap_or_default();
            if first.eq_ignore_ascii_case(".subrosa") || first.eq_ignore_ascii_case("CACHEDIR.TAG") {
                return Err(format!("task `{}` cannot write the reserved path `{path}`", self.name));
            }
            if file
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("rs"))
            {
                return Err(format!(
                    "keep generated Rust file `{path}` in `OUT_DIR` without the `target/` prefix"
                ));
            }
        }
        Ok(())
    }
}

/// The settings of the workspace root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// The generators of a virtual workspace. Package generators move to [`Package`] during resolution.
    pub(crate) generators: Vec<Generator>,
    /// Package names selected by plain build, check, and test commands. An absent list selects every member.
    pub default_members: Option<Vec<String>>,
    /// The built-in target for commands that omit `--target`.
    pub default_target: Option<String>,
    /// `[profile.*]`, in source order.
    pub profiles: Vec<Profile>,
    /// `[target."<platform>"]`, in source order.
    pub targets: Vec<TargetFlags>,
    /// `[toolchain]`.
    pub toolchain: Option<Toolchain>,
    /// `[toolchains]`: each custom toolchain, by name.
    pub toolchains: Vec<(String, toolchain::Custom)>,
    /// `[patch]`: replacement sources by package name.
    pub patches: Vec<Patch>,
    /// `[registries]`: each alternative registry, by name, and the URL of its sparse index.
    pub registries: Vec<(String, String)>,
    /// `[vendor] dir`: the directory, relative to the root, that holds the sources of each lock, which `sr vendor`
    /// writes and each build reads.
    pub vendor: Option<String>,
    /// The root's `[lints]`, covering every first-party crate.
    pub lints: Vec<Lint>,
    /// Whether the root `[lints]` has a `clippy` table, also an empty one, so each check of a member runs Clippy.
    pub clippy: bool,
    /// `[policy] duplicates`.
    pub duplicates: Option<&'static str>,
    /// `[policy] required`.
    pub required: Vec<&'static str>,
    /// `[policy] unify-exempt`. The name `*` selects every third-party package.
    pub unify_exempt: Vec<String>,
    /// `[policy] min-publish-age`, in seconds. `None` when absent: 7 days.
    pub min_publish_age: Option<u64>,
    /// The root supply-chain policy.
    pub supply: Option<Box<supply::Supply>>,
    /// `[policy.allow]`: each entry, in source order.
    pub allow: Vec<Allowance>,
    /// `[env]`: each variable that each action, each run unit, and the program of `sr run` get, in source order.
    pub env: Vec<(String, EnvValue)>,
}

impl Settings {
    /// Whether a dependency can take features from unselected members of its domain.
    pub(crate) fn domain_features(&self) -> bool {
        !self.unify_exempt.iter().any(|name| name == "*")
    }
}

/// The root `[test]`. It is no setting of the outline, so an edit of it leaves the outline
/// equal, and no build keys its actions again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestSettings {
    /// `timeout`: the seconds that one test can take, after which subrosa stops its process. A process of several tests
    /// gets them for each one.
    pub timeout: Option<u32>,
    /// `slow`: the seconds after which subrosa reports one test as slow, and a process of several tests as `timeout`.
    pub slow: Option<u32>,
    /// `retries`: how many times subrosa runs the failed tests of a test binary again.
    pub retries: u32,
    /// `[test.groups.<name>]`, in the order of the manifest.
    pub groups: Vec<TestGroup>,
    /// `reuse`: whether a pass that the store holds for the inputs of a case stands for its run. It is on by default.
    pub reuse: bool,
    /// Inherited variables to remove before the test runner supplies its environment.
    pub unset_env: Vec<String>,
    /// `select`: the words of a run of tests whose command line has none.
    pub select: Option<Selector>,
}

impl Default for TestSettings {
    fn default() -> Self {
        Self {
            timeout: None,
            slow: None,
            retries: 0,
            groups: Vec::new(),
            reuse: true,
            unset_env: Vec::new(),
            select: None,
        }
    }
}

/// A group of tests of the root `[test]`: the tests that its selectors take, and the settings
/// that it sets for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestGroup {
    /// Its name.
    pub name: String,
    /// `tests`: the group takes each test that one of them takes.
    pub tests: Vec<Selector>,
    /// Runtime variables and the workspace binaries that supply them.
    pub fixtures: Vec<(String, String)>,
    /// `threads`: the places of the group, the most of its cases that run at once in a run.
    pub threads: Option<u32>,
    /// `cores`: the tokens of one case of the group.
    pub cores: Option<Cores>,
    /// `timeout`, as in `[test]`.
    pub timeout: Option<u32>,
    /// `slow`, as in `[test]`.
    pub slow: Option<u32>,
    /// `retries`, as in `[test]`.
    pub retries: Option<u32>,
    /// `process`: how the cases of each libtest binary that the group takes run.
    pub process: Option<Process>,
}

/// How the cases of a libtest binary run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Process {
    /// `"each"`, the default: each case runs in a process of its own.
    Each,
    /// `"shared"`: the cases run in one process, as `cargo test` runs them. So a case sees the state that another case
    /// leaves in the process, such as a global default.
    Shared,
}

/// The tokens of one case of a group: a count, or each token of the job count (`"all"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cores {
    /// This many tokens.
    Count(u32),
    /// Each token of the job count.
    All,
}

/// The settings of one case: each from the first group that takes the case and sets it, else
/// from the root `[test]`. A group is named by its index in [`TestSettings::groups`].
#[derive(Clone, Copy, Debug)]
pub struct CaseSettings {
    /// The seconds that the case can take, and the group that sets them, else `None` for the root `[test]`.
    pub timeout: Option<(u32, Option<usize>)>,
    /// The seconds after which the case is slow, and the group that sets them, as for `timeout`.
    pub slow: Option<(u32, Option<usize>)>,
    /// How many times a failed case runs again.
    pub retries: u32,
    /// The group whose places the case takes, and its `threads`.
    pub threads: Option<(usize, u32)>,
    /// The tokens of the case.
    pub cores: Option<Cores>,
}

impl CaseSettings {
    /// Whether the case runs on a grant of its own: a group sets its `threads` or its `cores`.
    #[must_use]
    pub const fn grouped(&self) -> bool {
        self.threads.is_some() || self.cores.is_some()
    }

    /// The tokens that the case asks for: its `cores`, else one. `"all"` asks for each token, and the scheduler then
    /// gives the job count.
    #[must_use]
    pub fn tokens(&self) -> usize {
        match self.cores {
            Some(Cores::Count(count)) => usize::try_from(count).unwrap_or(usize::MAX),
            Some(Cores::All) => usize::MAX,
            None => 1,
        }
    }
}

impl TestSettings {
    /// The index of each group that can take a case with the identities `ids`, whose own name
    /// is not known. A run unit with none checks no name of a case.
    #[must_use]
    pub fn candidates(&self, ids: &[TestIdentity<'_>]) -> Vec<usize> {
        (self.groups.iter().enumerate())
            .filter(|(_, group)| group.tests.iter().any(|selector| selector.takes(ids)))
            .map(|(at, _)| at)
            .collect()
    }

    /// The settings of a case from the groups at `candidates`, in the order of the manifest. `cases` holds the
    /// identities of the case. For a run of one process, it holds those of each case that the run chose. A group takes
    /// the case when one of its selectors takes the identities of one of them. So no group takes a run with no case.
    /// Each key comes from the first group that takes the case and sets that key, else from the root `[test]`.
    #[must_use]
    pub fn case(&self, candidates: &[usize], cases: &[Vec<TestIdentity<'_>>]) -> CaseSettings {
        let (mut timeout, mut slow, mut retries, mut threads, mut cores) = (None, None, None, None, None);
        for &at in candidates {
            let group = &self.groups[at];
            let takes = |ids: &Vec<TestIdentity<'_>>| group.tests.iter().any(|selector| selector.takes(ids));
            if !cases.iter().any(takes) {
                continue;
            }
            timeout = timeout.or_else(|| group.timeout.map(|seconds| (seconds, Some(at))));
            slow = slow.or_else(|| group.slow.map(|seconds| (seconds, Some(at))));
            retries = retries.or(group.retries);
            threads = threads.or_else(|| group.threads.map(|threads| (at, threads)));
            cores = cores.or(group.cores);
        }
        CaseSettings {
            timeout: timeout.or_else(|| self.timeout.map(|seconds| (seconds, None))),
            slow: slow.or_else(|| self.slow.map(|seconds| (seconds, None))),
            retries: retries.unwrap_or(self.retries),
            threads,
            cores,
        }
    }

    /// Whether the cases of a run unit run in one process: the first group at `candidates`, the groups that can take its
    /// cases, that sets `process` sets `"shared"`. A group that sets `process` names no test, so it takes each case of
    /// the unit or none.
    #[must_use]
    pub fn shared(&self, candidates: &[usize]) -> bool {
        candidates.iter().find_map(|&at| self.groups[at].process) == Some(Process::Shared)
    }

    /// The table of the root `subrosa.toml` that sets a value of a case: that of the group at `group`, else `[test]`.
    #[must_use]
    pub fn table(&self, group: Option<usize>) -> String {
        match group.and_then(|at| self.groups.get(at)) {
            Some(group) => group_table(&group.name),
            None => "[test]".to_owned(),
        }
    }
}

/// Select the first free name from `base`, `base-2`, and its successors.
/// A namespace of N entries can occupy at most N candidates.
pub(crate) fn free_name<'a>(base: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    let mut name = base.to_owned();
    for (offset, _) in taken.clone().enumerate() {
        if !taken.clone().any(|held| held == name) {
            break;
        }
        name = format!("{base}-{}", offset + 2);
    }
    name
}

/// The header of the group `name` of the root `[test]`, with the name as TOML writes a key: `[test.groups.db]`, or
/// `[test.groups."two words"]`.
pub(crate) fn group_table(name: &str) -> String {
    format!("[test.groups.{}]", crate::format::toml::key(name))
}

/// Whether `pattern` is a pattern of `fail` or `pass` of a `ui` crate, as trybuild takes one: a path of
/// files below the package, where `*` matches any run of the characters of one name, and a name `**` matches each
/// directory below, and none. The last name is no `**`.
pub(crate) fn case_pattern(pattern: &str) -> bool {
    let named = |name: &str| {
        !matches!(name, "" | "." | "..") && !name.contains("**") && !name.contains(['!', '?', '[', ']', '\\'])
    };
    pattern.rsplit('/').next().is_some_and(|last| last != "**")
        && pattern.split('/').all(|name| name == "**" || named(name))
}

/// The walk of a case pattern through the directories of its package. The caller takes each [`CaseWalk::step`]. Then
/// [`CaseWalk::files`] gives each file that the pattern names, from the package, in order. As in trybuild, `*` also
/// matches a hidden name. The walk goes at most [`CaseWalk::DEPTH`] directories down, so a cycle of symlinks ends.
pub(crate) struct CaseWalk<'p> {
    names: Vec<&'p str>,
    /// Each directory to list, from the package, and the place of the name of the pattern that its entries match.
    queue: Vec<(String, usize)>,
    files: Vec<String>,
    /// Each entry that the pattern takes whose name is not UTF-8, from the package.
    odd: Vec<PathBuf>,
}

impl<'p> CaseWalk<'p> {
    /// How many directories below the package a walk goes at most.
    const DEPTH: usize = 64;

    pub(crate) fn new(pattern: &'p str) -> Self {
        Self {
            names: pattern.split('/').collect(),
            queue: vec![(String::new(), 0)],
            files: Vec::new(),
            odd: Vec::new(),
        }
    }

    /// Lists the next directory below the package at `package`. `false` when the walk has none.
    pub(crate) async fn step(&mut self, r: &mut impl Reads, package: &Path) -> Result<bool, Failure> {
        let Some((dir, at)) = self.queue.pop() else {
            return Ok(false);
        };
        let path = package.join(&dir);
        let listed = r.get::<DirEntries>(&path).await?;
        let (name, last) = (self.names[at], at + 1 == self.names.len());
        let join = |file: &str| match dir.is_empty() {
            true => file.to_owned(),
            false => format!("{dir}/{file}"),
        };
        let deep = dir.split('/').count() >= Self::DEPTH;
        for entry in listed.iter().flatten() {
            // A name that is not UTF-8 matches as its lossy text, so a `*` takes it. trybuild skips it in silence.
            if !glob(name, &entry.name.to_string_lossy()) {
                continue;
            }
            let kind = followed(r, &path, entry).await?;
            let walk = match (name, kind) {
                ("**", EntryKind::Dir) => (!deep).then_some(at),
                (_, EntryKind::Dir) if !last && !deep => Some(at + 1),
                _ => None,
            };
            if walk.is_none() && !(kind == EntryKind::File && last) {
                continue;
            }
            let Some(file) = entry.name.to_str() else {
                self.odd.push(Path::new(&dir).join(entry.name));
                continue;
            };
            match walk {
                Some(at) => self.queue.push((join(file), at)),
                None => self.files.push(join(file)),
            }
        }
        if name == "**" {
            self.queue.push((dir, at + 1));
        }
        Ok(true)
    }

    /// Each file that the pattern names, from the package, once and in order. Then each file or directory that the
    /// pattern takes whose name is not UTF-8, from the package, in order: rustc compiles no case of such a path, and
    /// trybuild skips it.
    pub(crate) fn files(mut self) -> (Vec<String>, Vec<PathBuf>) {
        self.files.sort_unstable();
        self.files.dedup();
        self.odd.sort_unstable();
        self.odd.dedup();
        (self.files, self.odd)
    }
}

/// The value of an entry of the root `[env]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvValue {
    /// A string, as written.
    Text(String),
    /// A path relative to the workspace root. Each process gets its absolute spelling.
    Path(String),
    /// The commit of `HEAD` of the checkout ([`crate::vcs::Head`]). Only a compile gets it, so a commit keys again only
    /// the compiles that read it.
    Revision,
}

/// The identity of the registry `name`: the URL of its index in `registries`, the root `[registries]`.
/// crates.io, which `[registries]` never holds, keeps its name `crates-io`.
#[must_use]
pub(crate) fn registry<'r>(registries: &'r [(String, String)], name: &'r str) -> &'r str {
    (registries.iter())
        .find(|(known, _)| known == name)
        .map_or(name, |(_, url)| url.as_str())
}

/// An entry of `[policy.allow]`: what one rule permits, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowance {
    /// The rule: `duplicates`, `publish-age`, `publisher`, or `unused-dependencies`.
    pub rule: &'static str,
    /// What it covers.
    pub scope: Scope,
    /// For `duplicates`: the buckets of the duplicate, sorted.
    pub buckets: Vec<Bucket>,
    /// For `unused-dependencies`: the alias of each dependency entry of its package that the invariant keeps.
    pub aliases: Vec<String>,
    /// Why it holds.
    pub reason: String,
    /// When it stops holding: 00:00 UTC of its `expires` date, in seconds since the Unix epoch.
    pub expires: Option<i64>,
}

impl Allowance {
    /// Whether the entry holds at `now` and allows the records of the package `name` in `buckets` together, under the
    /// rule `duplicates`.
    #[must_use]
    pub fn allows(&self, name: &str, buckets: &[Bucket], now: i64) -> bool {
        self.rule == "duplicates"
            && matches!(&self.scope, Scope::Package(scope) if scope == name)
            && self.expires.is_none_or(|expires| now < expires)
            && buckets.iter().all(|bucket| self.buckets.contains(bucket))
    }

    /// Whether `sr import` wrote the entry: its reason starts with `imported`. Such an entry
    /// that applies to nothing gives a warning, not an error.
    #[must_use]
    pub fn imported(&self) -> bool {
        self.reason.starts_with("imported")
    }
}

/// What an entry of `[policy.allow]` covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// A package, by name.
    Package(String),
    /// A registry, by name.
    Registry(String),
}

/// A profile's overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    /// Its name.
    pub name: String,
    /// The profile it starts from. Only custom profiles have one.
    pub inherits: Option<String>,
    /// `cfg`: each cfg that each crate of the target compiles with, such as `loom`. A profile that inherits this one adds
    /// its own.
    pub cfg: Vec<String>,
    /// Settings for each unit. The settings of a class come first.
    pub own: ProfileSettings,
    /// `[profile.<name>.deps]`: settings for the target units of dependencies.
    pub deps: ProfileSettings,
    /// `[profile.<name>.host]`: settings for host units.
    pub host: ProfileSettings,
    /// `[profile.<name>.packages.<package>]`: settings for each unit of a package, by its name. They come before the
    /// settings of its class. The name `"*"` takes each third-party package, after the table of its name.
    pub packages: Vec<(String, ProfileSettings)>,
}

/// Codegen settings. `None` keeps the inherited value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileSettings {
    /// `0` to `3`, `s`, or `z`.
    pub opt_level: Option<&'static str>,
    /// `none`, `line-directives`, `line-tables`, `limited`, or `full`.
    pub debug: Option<&'static str>,
    /// The split debug layout that the profile requests for targets that support it.
    pub split_debuginfo: Option<&'static str>,
    /// `off`, `thin`, or `fat`.
    pub lto: Option<&'static str>,
    /// Codegen units.
    pub codegen_units: Option<u32>,
    /// `unwind` or `abort`.
    pub panic: Option<&'static str>,
    /// Strip symbols.
    pub strip: Option<bool>,
    /// Integer overflow checks.
    pub overflow_checks: Option<bool>,
    /// `debug_assert!` and `cfg(debug_assertions)`.
    pub debug_assertions: Option<bool>,
    /// Keep frame pointers.
    pub frame_pointers: Option<bool>,
    /// Extra rustc flags, in order.
    pub rustflags: Vec<String>,
}

/// The linker, compiler flags, and test runner for a platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetFlags {
    /// A platform condition that names platform facts alone.
    pub condition: Condition,
    /// The program that rustc and rustdoc use to link for this target.
    pub linker: Option<String>,
    /// rustc options, which come after the `rustflags` of the profile.
    pub rustflags: Vec<String>,
    /// The program that starts each test of the target, by its path from the root, its absolute path or its name in
    /// `PATH`, then its arguments. Empty for none.
    pub runner: Vec<String>,
    /// The custom toolchain of `[toolchains]` that compiles each crate for the target. The condition is its triple.
    pub toolchain: Option<String>,
    /// The profile of each crate for the target, in place of that of the command. The condition is its triple.
    pub profile: Option<String>,
}

/// `[toolchain]`: what the lock cannot choose by itself. Without a channel, the
/// lock records the newest stable release at or above `rust-version`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    /// A release, `stable`, `beta`, `nightly`, or `nightly-YYYY-MM-DD`.
    pub channel: Option<String>,
    /// Extra targets. A set closes the target set of resolution.
    pub targets: Vec<String>,
    /// Each target whose standard library each view of an installed toolchain holds, beside the targets of a build. It
    /// changes no resolution.
    pub std: Vec<String>,
    /// Each component that each view of an installed toolchain holds, such as `rust-src`.
    pub components: Vec<String>,
    /// The input of the `nightly` role: `nightly` or `nightly-YYYY-MM-DD`.
    pub nightly: Option<String>,
}

/// The input of the `nightly` role for the root `[toolchain]` `toolchain`: its key `nightly`, else
/// `nightly`. `None` when its `channel` is a nightly, which then serves the role, so the lock holds no other record.
#[must_use]
pub fn nightly(toolchain: Option<&Toolchain>) -> Option<&str> {
    let channel = toolchain.and_then(|toolchain| toolchain.channel.as_deref());
    if channel.is_some_and(|channel| channel.starts_with("nightly")) {
        return None;
    }
    Some(
        toolchain
            .and_then(|toolchain| toolchain.nightly.as_deref())
            .unwrap_or("nightly"),
    )
}

/// A replacement source for a package across the domain graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    /// The key when the entry names another package.
    pub alias: Option<String>,
    /// The domain of the declaring workspace. An absent domain covers all domains.
    pub domain: Option<String>,
    /// The registry to replace. An absent registry covers each registry.
    pub from: Option<String>,
    /// The package replaced.
    pub name: String,
    /// The replacement.
    pub source: Source,
    /// The version: of a registry replacement, or of a git or a path replacement that writes one, which Cargo checks
    /// against the package of its source.
    pub version: Option<VersionReq>,
}

impl Patch {
    /// The key of this entry in the manifest and the lock.
    #[must_use]
    pub fn key(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.name)
    }

    /// Whether the entry covers this domain.
    pub(crate) fn covers(&self, domain: &str) -> bool {
        self.domain.as_deref().is_none_or(|scope| scope == domain)
    }
}

/// Where a project is: its root directory, whether that holds a `[workspace]` (otherwise it is a lone package), and
/// where its native files and its outputs are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    /// The root directory, absolute. Each key of the project holds its root, so a clone shares the path.
    pub dir: Arc<Path>,
    /// Whether its manifest holds `[workspace]`.
    pub workspace: bool,
    /// The output directory of a trial (overview §3.3, "Trial"): the root is a Cargo checkout with no `subrosa.toml`,
    /// and the native files that its lowering gives are in [`TRIAL_NATIVE`] there. `None` for a native root.
    pub trial: Option<Arc<Path>>,
    /// Whether the project is read from its manifests alone, as `sr build --deps` reads it. A package of the root then
    /// takes its library and its build script by the conventions of its manifest, and lists no directory to find them
    /// (`discover::manifest_layout`). A declaration of a crate that no file gives configures nothing.
    pub deps: bool,
}

/// The directory of the native files of a trial, in its output directory. A name that starts with `.` is no Cargo
/// profile and no target triple, so no output of a build takes it.
pub const TRIAL_NATIVE: &str = ".manifests";

/// The file of [`TRIAL_NATIVE`] that names the sysroot that rustup selects for Cargo at the root of a trial, when its
/// release is stable and meets each `rust-version`. The trial takes it with no lock record.
pub const TRIAL_RUSTUP: &str = ".rustup";

/// The file of [`TRIAL_NATIVE`] that stamps the lowering of a trial: a line for each native file, with the digest of
/// the bytes that the lowering gave for it and its path (`ops::import::trial_native`).
pub const TRIAL_STAMP: &str = ".lowered";

impl Root {
    /// The directory that holds the native files of the root, laid out as the root: the root itself, or the directory
    /// [`TRIAL_NATIVE`] of a trial. Each query that reads a native file takes it as its key.
    #[must_use]
    pub fn native(&self) -> Arc<Path> {
        match &self.trial {
            None => Arc::clone(&self.dir),
            Some(out) => Arc::from(out.join(TRIAL_NATIVE)),
        }
    }

    /// The name of the manifest beside the sources of each package: `subrosa.toml`, or `Cargo.toml` in a trial.
    pub(crate) fn manifest(&self) -> &'static str {
        match self.trial {
            None => crate::MANIFEST,
            Some(_) => "Cargo.toml",
        }
    }

    /// The file whose real path gives the real path of the project: the root manifest, or `Cargo.toml` of a trial.
    #[must_use]
    pub fn anchor(&self) -> PathBuf {
        self.dir.join(self.manifest())
    }

    /// The directory of the outputs of the root: `target` below the root, or the output directory of a trial.
    #[must_use]
    pub fn out(&self) -> PathBuf {
        self.out_of(&self.dir)
    }

    /// The directory of the links to the link outputs of a build, relative to the root: `target/.subrosa/links`, as each
    /// root and each worktree spells it, or `links` beside the output directory of a trial, which is that same path when
    /// Cargo takes `target/` below the root. `None` for a trial whose Cargo target directory is not below the root: its
    /// link outputs then take their absolute paths.
    #[must_use]
    pub fn links(&self) -> Option<PathBuf> {
        match &self.trial {
            None => Some(Path::new("target").join(".subrosa").join("links")),
            Some(out) => Some(out.parent()?.join("links").strip_prefix(&self.dir).ok()?.to_path_buf()),
        }
    }

    /// [`Root::out`] below `real`, the real path of the root, which `project::real` gives. The output directory of a trial
    /// is absolute.
    #[must_use]
    pub fn out_of(&self, real: &Path) -> PathBuf {
        match &self.trial {
            None => real.join("target"),
            Some(out) => out.to_path_buf(),
        }
    }
}

/// Loads the project containing `start` with a fresh engine.
///
/// # Errors
///
/// Every problem found, each as a coded diagnostic.
pub async fn load(runtime: &rt::Context, start: &Path) -> Result<Project, Vec<Diagnostic>> {
    let mut engine = Engine::new(runtime, Variables::default());
    let root = find(runtime, &mut engine, start).await?;
    load_in(runtime, &mut engine, &root).await.map(|(project, _)| project)
}

/// The root of the project containing `start`, which `engine` takes as a root of its run.
///
/// # Errors
///
/// SR1001, SR1009, or SR1010.
pub async fn find(runtime: &rt::Context, engine: &mut Engine, start: &Path) -> Result<Value<Root>, Vec<Diagnostic>> {
    let start = absolute_start(start)?;
    let root = engine.get::<Discover>(runtime, &start).await?;
    engine.root(&root.dir);
    if let Some(out) = &root.trial {
        engine.root(out);
    }
    Ok(root)
}

fn absolute_start(start: &Path) -> Result<PathBuf, Failure> {
    std::path::absolute(start).map_err(|error| {
        vec![Diagnostic::error(
            "SR1001",
            format!("cannot resolve `{}`: {error}", start.display()),
        )]
    })
}

/// Loads the project at `root` through `engine`, which uses again each fact
/// that is still valid from earlier runs. Also returns the fingerprint of the
/// result: the identity of this declared view.
///
/// # Errors
///
/// Each problem found, as a coded diagnostic.
pub async fn load_in(
    runtime: &rt::Context,
    engine: &mut Engine,
    root: &Root,
) -> Result<(Project, B3), Vec<Diagnostic>> {
    let outline = engine.get::<Load>(runtime, root).await?;
    let identity = *engine.get::<Identity>(runtime, root).await?;
    let mut packages = Vec::with_capacity(outline.packages.len());
    for dir in outline.packages.iter() {
        packages.push(
            engine
                .encoded::<Resolve>(runtime, &(root.clone(), dir.to_path_buf()))
                .await?,
        );
    }
    let project = Project {
        names: Arc::clone(engine.names()),
        root: root.dir.to_path_buf(),
        packages,
        domains: outline.domains.clone(),
        package_domains: outline.package_domains.clone(),
        settings: outline.settings.clone(),
    };
    Ok((project, identity))
}

/// The real path of the project at `root`: the working directory of each action.
pub(crate) async fn real(cx: &mut impl crate::engine::Reads, root: &Root) -> Result<PathBuf, Failure> {
    let manifest = cx.get::<RealPath>(&root.anchor()).await?;
    Ok(real_of(root, (*manifest).as_deref()))
}

/// The real path of the project at `root`, from `manifest`: the real path of its `subrosa.toml`, which `RealPath` gives.
pub(crate) fn real_of(root: &Root, manifest: Option<&Path>) -> PathBuf {
    manifest.and_then(Path::parent).unwrap_or(&root.dir).to_path_buf()
}

/// The directory nearest the top of `path` whose own name is not UTF-8, or `path` when no single name shows it. `None`
/// when `path` is UTF-8. Each rustc refuses an argument that is not UTF-8, so a diagnostic names this directory as the
/// one to rename.
pub(crate) fn not_utf8_dir(path: &Path) -> Option<&Path> {
    if path.to_str().is_some() {
        return None;
    }
    let named = |dir: &&Path| dir.file_name().is_some_and(|name| name.to_str().is_none());
    Some(path.ancestors().filter(named).last().unwrap_or(path))
}

/// SR5067 for `path`, relative to a package or a root, which holds a name that is not UTF-8 and which a command must
/// give as text for the reason `cause`. Its lossy text names another file, so no reader takes it. This is the error
/// form, for a reader where Cargo refuses such a path or cannot work with it. [`skipped`] is the warning form. SR5050
/// refuses a root of such a path, and SR1011 a `*` of `members` that takes one.
pub(crate) fn not_utf8(path: &Path, cause: &str) -> Diagnostic {
    utf8_rule(Diagnostic::error, path, cause)
}

/// SR5067 as a warning for `path`, relative to the root, which a reader skips because its name is not UTF-8, as Cargo
/// and trybuild skip it. `cause` says what the skip leaves out.
pub(crate) fn skipped(path: &Path, cause: &str) -> Diagnostic {
    utf8_rule(Diagnostic::warning, path, cause)
}

/// SR5067 of `form` for `path`, with the note `cause` and the name to change.
fn utf8_rule(form: fn(&'static str, String) -> Diagnostic, path: &Path, cause: &str) -> Diagnostic {
    let odd = not_utf8_dir(path).unwrap_or(path);
    let message = format!("the path `{}` is not UTF-8", slashed(path));
    (form("SR5067", message).note(cause)).help(format!("rename `{}`", slashed(odd)))
}

/// Gives each path below the root `from` the root `to`, in lexical normal form. Windows keeps the spelling that a
/// process gives its working directory, such as an 8.3 name or a junction. So the root as a request names it and the
/// real path of the root can differ as text.
pub(crate) struct Rebase<'p> {
    /// The root that a path names.
    pub(crate) from: &'p Path,
    /// The root that the path takes.
    pub(crate) to: &'p Path,
}

impl Rebase<'_> {
    /// `path` below `to` when it is below `from`. Else `path`.
    pub(crate) fn path(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(self.from) {
            Ok(rest) => crate::sys::fs::normal(&self.to.join(rest)),
            Err(_) => path.to_path_buf(),
        }
    }

    /// The text of [`Rebase::path`].
    pub(crate) fn text(&self, path: impl AsRef<Path>) -> String {
        self.path(path.as_ref()).to_string_lossy().into_owned()
    }
}

/// The toolchain that the project at `root` selects.
pub(crate) async fn toolchain(cx: &mut Cx<'_>, root: &Root) -> Result<Value<toolchain::Toolchain>, Failure> {
    let selection = cx.get::<Selected>(root).await?;
    cx.get::<toolchain::Find>(&selection).await
}

/// Toolchain selection at a project root. Includes `[toolchain] channel` from the root manifest alone
/// and the build toolchain's `subrosa.lock` record.
#[derive(Debug)]
pub struct Selected;

impl Query for Selected {
    const NAME: &'static str = "Selected";
    type Key = Root;
    type Value = toolchain::Selection;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<toolchain::Selection, Failure> {
        // The sources of a standard library build with the compiler beside them. No machine key names its path.
        if let Some(sysroot) = toolchain::sysroot_of(&root.dir) {
            return Ok(toolchain::Selection {
                channel: Some(sysroot.display().to_string()),
                rustup: Some(sysroot.to_owned()),
                ..toolchain::Selection::default()
            });
        }
        let key = (root.native(), PathBuf::new(), role(root, Path::new("")));
        let draft = cx.get::<Manifest>(&key).await?;
        let settings = (*draft).as_ref().and_then(|draft| draft.settings.toolchain.as_ref());
        let rustup = if root.trial.is_some() {
            cx.read(&root.native().join(TRIAL_RUSTUP)).await?
        } else {
            None
        };
        let rustup = rustup.as_deref().and_then(|bytes| std::str::from_utf8(bytes).ok());
        selection(cx, root, settings, rustup).await
    }
}

/// The compiler that a context names (`Outline::context`), with the record in the lock of its domain for a channel of
/// Rust. `None` for a context that takes the compiler of the project.
#[derive(Debug)]
pub struct NamedCompiler;

impl Query for NamedCompiler {
    const NAME: &'static str = "NamedCompiler";
    type Key = (Root, usize);
    type Value = Option<toolchain::Selection>;

    async fn compute(cx: &mut Cx<'_>, (root, context): &(Root, usize)) -> Result<Self::Value, Failure> {
        let outline = cx.get::<Load>(root).await?;
        let (Some(channel), _) = outline.named(*context) else {
            return Ok(None);
        };
        let custom = outline.custom(*context).cloned();
        let pin = match custom {
            Some(_) => None,
            None => {
                let domain = *context % outline.domains.len();
                let file = crate::resolve::file(domain, &outline.domains[domain].name);
                crate::resolve::pinned(cx, root, &file, Some(channel)).await?
            }
        };
        Ok(Some(toolchain::Selection {
            channel: Some(channel.clone()),
            pin,
            custom,
            ..toolchain::Selection::default()
        }))
    }
}

/// The compiler of the crates of a project for a target: that of its `[target]` entry, else that of the project. No other
/// compiler has to know the target.
#[derive(Debug)]
pub struct TargetCompiler;

impl Query for TargetCompiler {
    const NAME: &'static str = "TargetCompiler";
    type Key = (Root, String);
    type Value = toolchain::Selection;

    async fn compute(cx: &mut Cx<'_>, (root, target): &(Root, String)) -> Result<Self::Value, Failure> {
        let context = cx.get::<Load>(root).await?.context(0, target);
        let named = cx.get::<NamedCompiler>(&(root.clone(), context)).await?;
        Ok(match &*named {
            Some(selection) => selection.clone(),
            None => (*cx.get::<Selected>(root).await?).clone(),
        })
    }
}

async fn selection(
    cx: &mut Cx<'_>,
    root: &Root,
    settings: Option<&Toolchain>,
    rustup: Option<&str>,
) -> Result<toolchain::Selection, Failure> {
    let channel = settings.and_then(|settings| settings.channel.clone());
    let (mut std, mut components) = settings
        .map(|settings| {
            (
                [&*settings.targets, &*settings.std].concat(),
                settings.components.clone(),
            )
        })
        .unwrap_or_default();
    for name in &mut std {
        name.truncate(toolchain::portable::split(name)?.0.len());
    }
    for list in [&mut std, &mut components] {
        list.sort_unstable();
        list.dedup();
    }
    let mut selection = toolchain::Selection {
        channel,
        std,
        components,
        ..toolchain::Selection::default()
    };
    // A trial takes the sysroot of rustup that serves it, with no lock record, so it needs no dist.
    if let Some(selected) = rustup {
        selection.rustup = toolchain::rustup_trial(cx, Path::new(selected), &selection).await?;
    }
    if selection.rustup.is_none() {
        selection.pin = crate::resolve::pinned(cx, root, crate::LOCK, selection.channel.as_deref()).await?;
        if selection.channel.is_none()
            && let Some(pin) = &selection.pin
            && pin.channel != "stable"
        {
            selection.channel = Some(pin.channel.clone());
        }
    }
    Ok(selection)
}

/// Select Rust for an inventory without writing the native files of a Cargo trial.
pub(crate) struct TrialSelection;

impl Query for TrialSelection {
    const NAME: &'static str = "TrialSelection";
    type Key = Root;
    type Value = toolchain::Selection;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Self::Value, Failure> {
        let trial = cx.get::<import::TrialLowering>(&root.dir.to_path_buf()).await?;
        let file = |name: &str| {
            trial
                .files
                .iter()
                .find(|(path, _)| path == name)
                .map(|(_, text)| text.as_str())
        };
        let text = file(crate::MANIFEST)
            .ok_or_else(|| vec![Diagnostic::error("SR1001", "the Cargo trial has no root manifest")])?;
        let document = discover::parse(crate::MANIFEST, text).map_err(|error| vec![error])?;
        let role = if document.get(document.root(), "workspace").is_some() {
            Role::Workspace
        } else {
            Role::Lone
        };
        let draft = manifest::lower(&document, role, crate::MANIFEST, text, &mut cx.names().write())?;
        selection(cx, root, draft.settings.toolchain.as_ref(), file(TRIAL_RUSTUP)).await
    }
}

/// Every query a project's state file may hold.
pub const QUERIES: &[Kind] = &[
    Kind::of::<crate::exec::LinkerEntry>(),
    Kind::of::<FileDigest>(),
    Kind::of::<DirEntries>(),
    Kind::of::<Env>(),
    Kind::of::<EnvOs>(),
    Kind::of::<inputs::Shell>(),
    Kind::of::<inputs::Home>(),
    Kind::of::<RealPath>(),
    Kind::of::<Digest>(),
    Kind::of::<Tree>(),
    Kind::of::<Drift>(),
    Kind::of::<Written>(),
    Kind::of::<Rewritten>(),
    Kind::of::<PathKind>(),
    Kind::of::<inputs::Modified>(),
    Kind::of::<Rights>(),
    Kind::of::<inputs::NativeMetadata>(),
    Kind::of::<inputs::Queried>(),
    Kind::of::<Executable>(),
    Kind::of::<Probe>(),
    Kind::of::<Selected>(),
    Kind::of::<NamedCompiler>(),
    Kind::of::<TargetCompiler>(),
    Kind::of::<crate::resolve::Stable>(),
    Kind::of::<toolchain::Find>(),
    Kind::of::<toolchain::inventory::Borrowed>(),
    Kind::of::<toolchain::inventory::User>(),
    Kind::of::<toolchain::Target>(),
    Kind::of::<toolchain::ArtifactName>(),
    Kind::of::<toolchain::Sysroot>(),
    Kind::of::<toolchain::Install>(),
    Kind::of::<toolchain::Requested>(),
    Kind::of::<toolchain::Unpublished>(),
    Kind::of::<cargo::Dependency>(),
    Kind::of::<ProgramProfile>(),
    Kind::of::<crate::source::Acquired>(),
    // The lowering of a trial and of `sr import` keeps its facts in the state too, so a later load knows each kind.
    Kind::of::<import::CargoMembership>(),
    Kind::of::<import::CargoShared>(),
    Kind::of::<import::CargoMember>(),
    Kind::of::<import::CargoPaths>(),
    Kind::of::<import::TrialLowering>(),
    Kind::of::<import::KeepsCargoLock>(),
    Kind::of::<inputs::EnvNames>(),
    Kind::of::<cargo::DependencyWorkspace>(),
    Kind::of::<ReplacedTests>(),
    Kind::of::<toolchain::CargoDefaults>(),
    Kind::of::<crate::exec::Bundled>(),
    Kind::of::<crate::exec::Unbundled>(),
    Kind::of::<config::Config>(),
    Kind::of::<config::Machine>(),
    Kind::of::<config::Overrides>(),
    Kind::of::<Discover>(),
    Kind::of::<CargoRoot>(),
    Kind::of::<CargoTarget>(),
    Kind::of::<Shape>(),
    Kind::of::<Members>(),
    Kind::of::<CargoForm>(),
    Kind::of::<Globbed>(),
    Kind::of::<Layout>(),
    Kind::of::<Inside>(),
    Kind::of::<Manifest>(),
    Kind::of::<PackageName>(),
    Kind::of::<CratePrelude>(),
    Kind::of::<CanRecordUnused>(),
    Kind::of::<RustSources>(),
    #[cfg(feature = "toolchain")]
    Kind::of::<lint::catalog::Settings>(),
    #[cfg(feature = "toolchain")]
    Kind::of::<lint::compare::RootLevels>(),
    #[cfg(feature = "toolchain")]
    Kind::of::<lint::compare::WorkspaceFeatures>(),
    #[cfg(feature = "toolchain")]
    Kind::of::<lint::krate::CrateLint>(),
    #[cfg(feature = "editor")]
    Kind::of::<lint::record::Record>(),
    #[cfg(feature = "editor")]
    Kind::of::<lint::Check>(),
    #[cfg(feature = "editor")]
    Kind::of::<lint::CheckedSource>(),
    #[cfg(feature = "editor")]
    Kind::of::<lint::ExpressionFiles>(),
    #[cfg(feature = "editor")]
    Kind::of::<lint::ModuleScopes>(),
    Kind::of::<Named>(),
    Kind::of::<CommandDefaults>(),
    Kind::of::<TestTable>(),
    Kind::of::<SelectsNative>(),
    Kind::of::<fmt::Natively>(),
    Kind::of::<fmt::Checked>(),
    Kind::of::<ProjectTools>(),
    Kind::of::<crate::resolve::ToolSolution>(),
    Kind::of::<crate::resolve::ToolBindings>(),
    Kind::of::<MemberIndex>(),
    Kind::of::<MemberDir>(),
    Kind::of::<OffersOf>(),
    Kind::of::<Shared>(),
    Kind::of::<DomainOf>(),
    Kind::of::<Defaults>(),
    Kind::of::<WorkspaceMetadata>(),
    Kind::of::<Resolve>(),
    Kind::of::<Skipped>(),
    Kind::of::<Load>(),
    Kind::of::<Identity>(),
    Kind::of::<crate::resolve::Request>(),
    Kind::of::<crate::resolve::Locked>(),
    Kind::of::<crate::resolve::Replayed>(),
    Kind::of::<crate::resolve::Audited>(),
    Kind::of::<crate::resolve::YankStatus>(),
    crate::ops::ci::supply::COVERAGE,
    Kind::of::<crate::resolve::Minimum>(),
    Kind::of::<crate::resolve::Nightly>(),
    Kind::of::<crate::resolve::Updated>(),
    Kind::of::<crate::resolve::Drafted>(),
    Kind::of::<crate::resolve::Explained>(),
    Kind::of::<crate::source::Vendored>(),
    Kind::of::<crate::resolve::Added>(),
    Kind::of::<crate::exec::Editor>(),
    Kind::of::<crate::view::Facts>(),
    Kind::of::<crate::view::CargoWorkspace>(),
    Kind::of::<crate::view::CargoMetadata>(),
    Kind::of::<crate::view::ServedLock>(),
    Kind::of::<crate::view::Answer>(),
    Kind::of::<crate::view::Export>(),
    Kind::of::<crate::view::Sourced>(),
    Kind::of::<crate::resolve::CargoLock>(),
    Kind::of::<crate::vcs::GitDir>(),
    Kind::of::<crate::vcs::Head>(),
    Kind::of::<crate::vcs::Tracked>(),
    Kind::of::<crate::vcs::CheckoutState>(),
    Kind::of::<crate::ops::export::Fresh>(),
    Kind::of::<crate::plan::DomainFeatures>(),
    Kind::of::<crate::plan::FeatureNames>(),
    Kind::of::<crate::plan::KeptIds>(),
    Kind::of::<crate::plan::Plan>(),
    Kind::of::<crate::plan::Compiler>(),
    Kind::of::<crate::plan::Lowered>(),
    Kind::of::<crate::plan::Fetched>(),
    Kind::of::<crate::exec::Severity>(),
    Kind::of::<crate::exec::Sourced>(),
    Kind::of::<crate::exec::Jobs>(),
    Kind::of::<crate::exec::Built>(),
    Kind::of::<crate::exec::Attempt>(),
    Kind::of::<crate::exec::Recall>(),
    Kind::of::<crate::exec::Retained>(),
    Kind::of::<crate::exec::Materialized>(),
    Kind::of::<crate::exec::TestLayout>(),
    Kind::of::<crate::exec::Program>(),
    Kind::of::<crate::exec::Runs>(),
    Kind::of::<crate::exec::Configured>(),
    Kind::of::<crate::exec::Formatted>(),
    Kind::of::<crate::exec::Packed>(),
    Kind::of::<crate::source::Files>(),
    Kind::of::<crate::source::Packaged>(),
    Kind::of::<Written<true>>(),
];

/// How the manifest in `dir` (relative to the root) is read.
fn role(root: &Root, dir: &Path) -> Role {
    match (dir.as_os_str().is_empty(), root.workspace) {
        (false, _) => Role::Member,
        (true, true) => Role::Workspace,
        (true, false) => Role::Lone,
    }
}

/// One manifest, checked and lowered: keyed by the root, the
/// directory relative to it, and how it is read. `None` for a member
/// directory that holds a nested workspace, which is never a member.
#[derive(Debug)]
struct Manifest;

impl Query for Manifest {
    const NAME: &'static str = "Manifest";
    type Key = (Arc<Path>, PathBuf, Role);
    type Value = Option<Draft>;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, dir, role): &(Arc<Path>, PathBuf, Role),
    ) -> Result<Option<Draft>, Failure> {
        let file = discover::display(dir, crate::MANIFEST);
        let Some(bytes) = cx.take(&root.join(dir).join(crate::MANIFEST)).await? else {
            return Err(vec![Diagnostic::error("SR1001", format!("`{file}` does not exist"))]);
        };
        let role = *role;
        let names = Arc::clone(cx.names());
        let overrides = match role {
            Role::Member => Vec::new(),
            Role::Workspace | Role::Lone => cx.get::<config::Overrides>(root).await?.to_vec(),
        };
        let (result, parsed) = cx
            .compute(bytes.len(), move || {
                let text = match discover::text(&file, &bytes) {
                    Ok(text) => text,
                    Err(errors) => return (Err(errors), 0),
                };
                let result = (|| {
                    let edited;
                    let text = match overrides.is_empty() {
                        true => text,
                        false => {
                            edited = config::overridden(text, &overrides)?;
                            &edited
                        }
                    };
                    let placed = |errors: Vec<Diagnostic>| match overrides.is_empty() {
                        true => errors,
                        false => (errors.into_iter())
                            .map(|error| {
                                error.note("`--set` adds its keys to this text, so a line can differ from the file")
                            })
                            .collect(),
                    };
                    let document = discover::parse(&file, text).map_err(|error| placed(vec![error]))?;
                    if role == Role::Member && document.get(document.root(), "workspace").is_some() {
                        return Ok(None);
                    }
                    let mut draft =
                        manifest::lower(&document, role, &file, text, &mut names.write()).map_err(placed)?;
                    draft.file = file;
                    draft.text = text.to_owned();
                    Ok(Some(draft))
                })();
                (result, text.len())
            })
            .await;
        cx.parsed(parsed);
        result
    }
}

/// The root package and target choices for a command. A warm plan reads these without decoding the whole manifest.
#[derive(Debug)]
pub(crate) struct CommandDefaults;

impl Query for CommandDefaults {
    const NAME: &'static str = "CommandDefaults";
    type Key = Root;
    type Value = (Option<Vec<String>>, Option<String>);

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Self::Value, Failure> {
        let key = (root.native(), PathBuf::new(), role(root, Path::new("")));
        let draft = cx.get::<Manifest>(&key).await?;
        Ok(draft
            .as_ref()
            .as_ref()
            .map(|draft| {
                (
                    draft.settings.default_members.clone(),
                    draft.settings.default_target.clone(),
                )
            })
            .unwrap_or_default())
    }
}

/// The root `[test]`. Test execution and changes to the test layout read it.
#[derive(Debug)]
pub(crate) struct TestTable;

impl Query for TestTable {
    const NAME: &'static str = "TestTable";
    type Key = Root;
    type Value = TestSettings;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<TestSettings, Failure> {
        let key = (root.native(), PathBuf::new(), role(root, Path::new("")));
        let draft = cx.get::<Manifest>(&key).await?;
        Ok((*draft).as_ref().map(|draft| draft.test.clone()).unwrap_or_default())
    }
}

/// Whether the native formatter formats the project. Only the root `[format] engine` selects the rustfmt of the toolchain,
/// so a Cargo checkout always takes the native one.
#[derive(Debug)]
pub(crate) struct SelectsNative;

impl Query for SelectsNative {
    const NAME: &'static str = "SelectsNative";
    type Key = Root;
    type Value = bool;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<bool, Failure> {
        if root.trial.is_some() {
            return Ok(true);
        }
        let key = (root.native(), PathBuf::new(), role(root, Path::new("")));
        let draft = cx.get::<Manifest>(&key).await?;
        Ok((*draft).as_ref().is_none_or(|draft| !draft.rustfmt))
    }
}

/// The root tool requirements. A tool change does not change application build inputs.
#[derive(Debug)]
pub(crate) struct ProjectTools;

impl Query for ProjectTools {
    const NAME: &'static str = "ProjectTools";
    type Key = Root;
    type Value = Vec<(Requirement, Option<Sym>, Option<Sym>)>;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Self::Value, Failure> {
        let key = (root.native(), PathBuf::new(), role(root, Path::new("")));
        let draft = cx.get::<Manifest>(&key).await?;
        Ok((*draft).as_ref().map(|draft| draft.tools.clone()).unwrap_or_default())
    }
}

/// The draft of the manifest in `dir`. The draft of a member lowers into its package, so it waits for its next reader in
/// its encoding. The draft of the root serves every package, so it stays decoded.
async fn lowered(cx: &mut Cx<'_>, root: &Root, dir: &Path) -> Result<Value<Option<Draft>>, Failure> {
    let key = (root.native(), dir.to_path_buf(), role(root, dir));
    if dir.as_os_str().is_empty() {
        cx.get::<Manifest>(&key).await
    } else {
        cx.lower::<Manifest>(&key).await
    }
}

/// The package name that a manifest declares. `None` for a nested workspace. It
/// is small, so name lookups stay green when a manifest changes in other
/// places.
#[derive(Debug)]
pub(crate) struct PackageName;

impl Query for PackageName {
    const NAME: &'static str = "PackageName";
    type Key = (Root, PathBuf);
    type Value = Option<Sym>;

    async fn compute(cx: &mut Cx<'_>, (root, dir): &(Root, PathBuf)) -> Result<Option<Sym>, Failure> {
        let draft = lowered(cx, root, dir).await?;
        draft
            .as_ref()
            .as_ref()
            .and_then(|draft| draft.package.as_ref())
            .map(|package| cx.intern(&package.name))
            .transpose()
    }
}

/// Whether discovery finds crates of `kind` in the package in `dir`. A package with no `discover` finds each kind.
pub(crate) async fn discovers(cx: &mut Cx<'_>, root: &Root, dir: &Path, kind: CrateKind) -> Result<bool, Failure> {
    let draft = cx
        .get::<Manifest>(&(root.native(), dir.to_path_buf(), role(root, dir)))
        .await?;
    let kinds = (draft.as_ref().as_ref())
        .and_then(|draft| draft.package.as_ref())
        .and_then(|package| package.discover.as_ref());
    Ok(kinds.is_none_or(|kinds| kinds.contains(&kind)))
}

/// The attributes that name `unused_crate_dependencies` and the first direct `#![feature(...)]` of a crate root.
/// Planning and context selection share one read. An edit after the prelude leaves both values unchanged.
#[derive(Debug)]
pub(crate) struct CratePrelude;

impl Query for CratePrelude {
    const NAME: &'static str = "CratePrelude";
    type Key = (PathBuf, Edition);
    type Value = (Vec<String>, Option<String>);

    async fn compute(cx: &mut Cx<'_>, (path, edition): &Self::Key) -> Result<Self::Value, Failure> {
        rust_source(cx, path, |source| crate::format::rustc::crate_prelude(source, *edition)).await
    }
}

/// Whether the crate root leaves `unused_crate_dependencies` to Subrosa.
/// The compiler arguments depend on this decision. A feature edit alone leaves them valid.
#[derive(Debug)]
pub(crate) struct CanRecordUnused;

impl Query for CanRecordUnused {
    const NAME: &'static str = "CanRecordUnused";
    type Key = (PathBuf, Edition);
    type Value = bool;

    async fn compute(cx: &mut Cx<'_>, root: &Self::Key) -> Result<bool, Failure> {
        Ok(cx.get::<CratePrelude>(root).await?.0.is_empty())
    }
}

/// Scan the Rust source in its file buffer. A missing file gives empty text.
/// Replace invalid UTF-8 for the scan. The compiler reports the invalid bytes.
async fn rust_source<T>(cx: &mut Cx<'_>, path: &Path, scan: impl FnOnce(&str) -> T) -> Result<T, Failure> {
    let source = cx.take(path).await?;
    let bytes = source.as_deref().map_or(&[][..], |bytes| &**bytes);
    Ok(scan(&String::from_utf8_lossy(bytes)))
}

/// The tests of a root file that `ui` crates replace. The key is the file with its edition, its path from
/// the root, and the `requires` of its crate. It also holds the name and the set of each replaced test of a crate of
/// that name. For each one, the value says whether the file holds a test of that name, at its top level or in an inline
/// module. It also gives the first difference of the set of such a test from the set of its `ui` crate. Then the value
/// says whether each test of the file is replaced and no other item can hold a test. `None` for a file that does not
/// read: its compile gives the error. The reader runs here, through the ledger, so a warm `sr test` with no edit of the
/// file reads nothing again. The engine keeps no bytes of the file.
#[derive(Debug)]
pub(crate) struct ReplacedTests;

impl Query for ReplacedTests {
    const NAME: &'static str = "ReplacedTests";
    type Key = ((PathBuf, Edition), String, (Vec<String>, Vec<(String, CaseSet)>));
    type Value = Option<(Vec<(bool, Option<String>)>, bool)>;

    async fn compute(cx: &mut Cx<'_>, (root, file, (requires, replaced)): &Self::Key) -> Result<Self::Value, Failure> {
        let (path, edition) = root;
        let read = rust_source(cx, path, |source| crate::format::rustc::test_source(source, *edition)).await?;
        let Some(read) = read else {
            return Ok(None);
        };
        // Two tests of one name can exist under two conditions, so each one must convert to the set.
        let held = (replaced.iter())
            .map(|(name, set)| {
                let mut named = read.tests.iter().filter(|test| test.name == *name).peekable();
                let holds = named.peek().is_some();
                (
                    holds,
                    named.find_map(|test| trybuild::difference(set, (&read.inner, requires), test, file)),
                )
            })
            .collect();
        let only = |test: &crate::format::rustc::TestFn| replaced.iter().any(|(name, _)| *name == test.name);
        let whole = read.more.is_none() && !read.tests.is_empty() && read.tests.iter().all(only);
        Ok(Some((held, whole)))
    }
}

/// SR1034: the `ui` crate of `replaced` cannot replace the test that it names, for `cause`.
pub(crate) fn unreplaced(names: &Interner, replaced: &Replaced, cause: String) -> Diagnostic {
    let (ui, krate) = (names.text(replaced.ui), names.text(replaced.krate));
    let message = format!(
        "crate `{ui}` of kind `ui` cannot replace the test `{}` of crate `{krate}`",
        replaced.test
    );
    let help = format!(
        "change crate `{ui}` to match the test, run `sr import` again, or remove `replaces` so that `sr test` runs the test"
    );
    Diagnostic::error("SR1034", message).note(cause).help(help)
}

/// SR1035: more than one crate of the name of the crate of `replaced` holds the test that it replaces, in `files`.
pub(crate) fn ambiguous(names: &Interner, replaced: &Replaced, files: &[String]) -> Diagnostic {
    let (ui, krate) = (names.text(replaced.ui), names.text(replaced.krate));
    let message = format!(
        "crate `{ui}` of kind `ui` replaces the test `{}` of crate `{krate}`, and more than one crate of that name holds it",
        replaced.test
    );
    Diagnostic::error("SR1035", message)
        .note(format!("{} each hold a test of that name", files.join(" and ")))
        .help("rename the test in each file but one, or remove `replaces` so that `sr test` runs each test")
}

/// The Rust sources of the package at the key directory, in path order: each `.rs` file of its [`Tree`], also one that no
/// compile reads, such as a module under the `cfg` of another target. Each one is its path below that directory, with
/// `/` between names, and its path.
#[derive(Debug)]
pub(crate) struct RustSources;

impl Query for RustSources {
    const NAME: &'static str = "RustSources";
    type Key = PathBuf;
    type Value = Vec<(String, PathBuf)>;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Vec<(String, PathBuf)>, Failure> {
        let (mut dirs, mut files) = (vec![(dir.clone(), String::new())], Vec::new());
        while let Some((path, shown)) = dirs.pop() {
            let entries = cx.get::<DirEntries>(&path).await?;
            let top = shown.is_empty();
            let Some(sources) = (*entries).as_ref().and_then(|entries| inputs::sources(entries, top)) else {
                continue;
            };
            for entry in sources {
                let name = entry.name.to_string_lossy();
                let shown = if top {
                    name.into_owned()
                } else {
                    format!("{shown}/{name}")
                };
                match followed(cx, &path, entry).await? {
                    EntryKind::Dir => dirs.push((path.join(entry.name), shown)),
                    EntryKind::File if shown.ends_with(".rs") => files.push((shown, path.join(entry.name))),
                    EntryKind::File | EntryKind::Other => {}
                }
            }
        }
        files.sort_unstable();
        Ok(files)
    }
}

/// The first place in a Rust source of the package at the key directory ([`RustSources`]) where each key name can name a
/// crate ([`crate::format::rustc::crate_lines`]), as `<path>:<line>`, with `/` between the names of the path below that
/// directory. The least path gives the place. `None` for a name that no source holds. The edition is that of the package.
/// The walk reads sources in path order until each name has a place, so an edit of a later file leaves the value equal.
/// The third key part holds the files that the caller reads itself. Each one is its path below the directory, with the
/// line that it gives each name. The walk reads no such file.
#[derive(Debug)]
pub(crate) struct Named;

impl Query for Named {
    const NAME: &'static str = "Named";
    type Key = ((PathBuf, Edition), Vec<String>, Vec<(String, Option<usize>)>);
    type Value = Vec<Option<String>>;

    async fn compute(cx: &mut Cx<'_>, (package, names, given): &Self::Key) -> Result<Vec<Option<String>>, Failure> {
        let (dir, edition) = package;
        let files = cx.get::<RustSources>(dir).await?;
        let mut places = vec![None; names.len()];
        for (shown, path) in files.iter() {
            if places.iter().all(Option::is_some) {
                break;
            }
            let lines = match given.iter().find(|(file, _)| file == shown) {
                Some(&(_, line)) => vec![line; names.len()],
                None => {
                    let lines = |source: &str| crate::format::rustc::crate_lines(source, *edition, names);
                    rust_source(cx, path, lines).await?
                }
            };
            for (place, line) in places.iter_mut().zip(lines) {
                if let (None, Some(line)) = (&place, line) {
                    *place = Some(format!("{shown}:{line}"));
                }
            }
        }
        Ok(places)
    }
}

/// Every package's name and directory: the root's package first, then the
/// members in path order. A repeated name is kept, and lookups take the
/// first. The second list holds the positions in name order, so a lookup is
/// a binary search.
#[derive(Debug)]
struct MemberIndex;

impl Query for MemberIndex {
    const NAME: &'static str = "MemberIndex";
    type Key = Root;
    type Value = Index;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Index, Failure> {
        let members = if root.workspace {
            Some(cx.get::<Members>(&root.native()).await?)
        } else {
            None
        };
        let (mut names, mut dirs) = (Vec::new(), Paths::default());
        for dir in std::iter::once(Path::new("")).chain(members.iter().flat_map(|members| members.iter())) {
            if let Some(name) = *cx.get::<PackageName>(&(root.clone(), dir.to_path_buf())).await? {
                names.push(name);
                dirs.push(dir);
            }
        }
        let interned = Arc::clone(cx.names());
        Ok(cx
            .compute(names.len() * size_of::<Sym>(), move || {
                let text = interned.read();
                let mut by_name: Vec<u32> = (0..u32::try_from(names.len()).unwrap_or(u32::MAX)).collect();
                // Stable, so the first of a repeated name stays first.
                by_name.sort_by(|&a, &b| text.text(names[a as usize]).cmp(text.text(names[b as usize])));
                drop(text);
                Index { names, dirs, by_name }
            })
            .await)
    }
}

/// [`MemberIndex`]: each package's name and directory, and their positions in name order. It encodes as the pairs,
/// then the positions.
#[derive(Debug)]
struct Index {
    names: Vec<Sym>,
    dirs: Paths,
    by_name: Vec<u32>,
}

/// The directory of the package named in the key, the first if repeated.
#[derive(Debug)]
pub(crate) struct MemberDir;

impl Query for MemberDir {
    const NAME: &'static str = "MemberDir";
    type Key = (Root, String);
    type Value = Option<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, (root, name): &(Root, String)) -> Result<Option<PathBuf>, Failure> {
        let index = cx.get::<MemberIndex>(root).await?;
        let names = cx.names().read();
        let found = |&position: &u32| names.text(index.names[position as usize]);
        let first = index
            .by_name
            .partition_point(|position| found(position) < name.as_str());
        Ok((index.by_name.get(first))
            .filter(|position| found(position) == name)
            .and_then(|&position| index.dirs.get(position as usize))
            .map(Path::to_path_buf))
    }
}

/// A domain's shared requirements in the root draft: `[workspace.deps]` for
/// the default domain (0), otherwise the domain's own `deps`.
fn shared(root: &Draft, domain: usize) -> &[Requirement] {
    match domain.checked_sub(1) {
        None => &root.requirements,
        Some(index) => (root.workspace.as_ref())
            .and_then(|workspace| workspace.domains.get(index))
            .map_or(&[], |domain| &domain.requirements),
    }
}

/// The workspace root's draft, read as a workspace.
async fn root_draft(cx: &mut Cx<'_>, root: &Arc<Path>) -> Result<Value<Option<Draft>>, Failure> {
    cx.get::<Manifest>(&(Arc::clone(root), PathBuf::new(), Role::Workspace))
        .await
}

/// One shared requirement by domain and name, the first if repeated. Each
/// dependency name is its own fact. Thus an edit to one shared requirement
/// computes again only the packages that name it.
#[derive(Debug)]
struct Shared;

impl Query for Shared {
    const NAME: &'static str = "Shared";
    type Key = (Arc<Path>, usize, String);
    type Value = Option<Requirement>;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, domain, name): &(Arc<Path>, usize, String),
    ) -> Result<Option<Requirement>, Failure> {
        let draft = root_draft(cx, root).await?;
        let names = cx.names().read();
        Ok((draft.as_ref().as_ref())
            .and_then(|draft| {
                shared(draft, *domain)
                    .iter()
                    .find(|requirement| names.text(requirement.name) == name)
            })
            .cloned())
    }
}

/// The domain of a workspace member: 1-based into `[domains.*]`, or 0 for the
/// default. SR1011 when two domains select it.
#[derive(Debug)]
struct DomainOf;

impl Query for DomainOf {
    const NAME: &'static str = "DomainOf";
    type Key = (Arc<Path>, PathBuf);
    type Value = usize;

    async fn compute(cx: &mut Cx<'_>, (root, dir): &(Arc<Path>, PathBuf)) -> Result<usize, Failure> {
        let draft = root_draft(cx, root).await?;
        let patterns: Vec<&[String]> = (draft.as_ref().as_ref())
            .and_then(|draft| draft.workspace.as_ref())
            .map(|workspace| {
                workspace
                    .domains
                    .iter()
                    .map(|domain| domain.members.as_slice())
                    .collect()
            })
            .unwrap_or_default();
        discover::domain(dir, &patterns).map_err(|message| vec![Diagnostic::error("SR1011", message)])
    }
}

/// What a package offers the packages that depend on it, so they recompute
/// only when this changes: its name, features, and cfgs.
#[derive(Clone, Debug)]
struct Offers {
    name: Sym,
    features: Vec<Sym>,
    cfgs: Vec<Cfg>,
}

impl Offers {
    fn of(package: &PackageDraft, names: &Names) -> io::Result<Self> {
        Ok(Self {
            name: names.intern(&package.name)?,
            features: package.features.iter().map(|feature| feature.name).collect(),
            cfgs: package.cfgs.clone(),
        })
    }
}

/// What the package in a directory offers its dependents.
#[derive(Debug)]
struct OffersOf;

impl Query for OffersOf {
    const NAME: &'static str = "Offers";
    type Key = (Root, PathBuf);
    type Value = Offers;

    async fn compute(cx: &mut Cx<'_>, (root, dir): &(Root, PathBuf)) -> Result<Offers, Failure> {
        let draft = cx
            .get::<Manifest>(&(root.native(), dir.clone(), role(root, dir)))
            .await?;
        let package = (draft.as_ref().as_ref()).and_then(|draft| draft.package.as_ref());
        let package = package.ok_or_else(|| {
            vec![Diagnostic::error(
                "SR9001",
                "internal error: a member without a package",
            )]
        })?;
        Offers::of(package, cx.names()).map_err(resource)
    }
}

/// The workspace's package defaults.
#[derive(Debug)]
struct Defaults;

impl Query for Defaults {
    const NAME: &'static str = "Defaults";
    type Key = Arc<Path>;
    type Value = Fields;

    async fn compute(cx: &mut Cx<'_>, root: &Arc<Path>) -> Result<Fields, Failure> {
        let draft = root_draft(cx, root).await?;
        Ok((draft.as_ref().as_ref())
            .and_then(|draft| draft.workspace.as_ref())
            .map(|workspace| workspace.defaults.clone())
            .unwrap_or_default())
    }
}

/// The root `[workspace.metadata]` as JSON, which the view gives to the Cargo files and to
/// `cargo metadata`. subrosa reads none of it, so it is no setting of the outline, and an edit of it keys no action again.
#[derive(Debug)]
pub(crate) struct WorkspaceMetadata;

impl Query for WorkspaceMetadata {
    const NAME: &'static str = "WorkspaceMetadata";
    type Key = Arc<Path>;
    type Value = Option<String>;

    async fn compute(cx: &mut Cx<'_>, root: &Arc<Path>) -> Result<Option<String>, Failure> {
        let draft = root_draft(cx, root).await?;
        Ok((draft.as_ref().as_ref())
            .and_then(|draft| draft.workspace.as_ref())
            .and_then(|workspace| workspace.metadata.clone()))
    }
}

/// The project: every manifest lowered, then every package resolved.
#[derive(Debug)]
pub(crate) struct Load;

impl Query for Load {
    const NAME: &'static str = "Load";
    type Key = Root;
    type Value = Outline;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Outline, Failure> {
        let native = root.native();
        // Only a command of a trial lowers its native files (overview §3.3, "Trial"). So a load of a Cargo checkout
        // that no trial lowered stops at SR1010, as each command that needs native manifests stops.
        if root.trial.is_some() && cx.get::<FileDigest>(&native.join(crate::MANIFEST)).await?.is_none() {
            return Err(vec![cargo_project(&root.dir)]);
        }
        let draft = cx
            .get::<Manifest>(&(Arc::clone(&native), PathBuf::new(), role(root, Path::new(""))))
            .await?;
        let Some(draft) = draft.as_ref() else {
            return Err(vec![Diagnostic::error(
                "SR9001",
                "internal error: the root manifest is a nested workspace",
            )]);
        };
        let mut dirs = Paths::default();
        dirs.push(Path::new(""));
        if root.workspace {
            for dir in cx.get::<Members>(&native).await?.iter() {
                dirs.push(dir);
            }
        }
        let dir = |index: usize| dirs.get(index).expect("an index below the length");
        // Every manifest lowers before any name resolves, so their errors come first.
        let mut errors = Vec::new();
        let mut packages = Vec::new();
        // Workers read the next batch of manifests while this one lowers.
        let manifests = |start: usize| {
            (start..dirs.len())
                .take(rt::INPUT_BATCH)
                .map(|index| native.join(dir(index)).join(crate::MANIFEST))
        };
        let mut prefetch = cx.start_ahead(manifests(0), std::iter::empty()).await?;
        for start in (0..dirs.len()).step_by(rt::INPUT_BATCH) {
            cx.finish_ahead(prefetch).await?;
            prefetch = cx
                .start_ahead(manifests(start + rt::INPUT_BATCH), std::iter::empty())
                .await?;
            for index in start..(start + rt::INPUT_BATCH).min(dirs.len()) {
                match cx.get::<PackageName>(&(root.clone(), dir(index).to_path_buf())).await {
                    Ok(name) => packages.extend((*name).map(|name| (name, index))),
                    Err(mut found) => errors.append(&mut found),
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut seen = FastSet::default();
        for &(name, index) in &packages {
            cx.cooperate().await;
            let dir = dir(index);
            if !seen.insert(name) {
                let member = cx
                    .get::<Manifest>(&(root.native(), dir.to_path_buf(), role(root, dir)))
                    .await?;
                if let Some(member) = member.as_ref() {
                    let span = member.package.as_ref().map(|package| package.span).unwrap_or_default();
                    let name = cx.names().read().text(name).to_owned();
                    errors.push(member.error(
                        "SR1011",
                        span,
                        format!("two members are named `{name}`"),
                        "duplicate name",
                    ));
                }
            }
        }
        for name in draft.settings.default_members.iter().flatten() {
            if !cx
                .names()
                .read()
                .get(name.as_bytes())
                .is_some_and(|name| seen.contains(&name))
            {
                errors.push(
                    Diagnostic::error(
                        "SR1011",
                        format!("no workspace member is named `{name}` in `default-members`"),
                    )
                    .help("select a package by its name in the root `[workspace]` table"),
                );
            }
        }
        let mut resolved = Paths::default();
        let mut package_domains = Vec::new();
        let patterns: Vec<&[String]> = (draft.workspace.iter())
            .flat_map(|workspace| &workspace.domains)
            .map(|domain| domain.members.as_slice())
            .collect();
        // Workers list the layout directories of the next packages while these resolve.
        let layouts = |start: usize| (packages.iter().skip(start)).map(|&(_, index)| root.dir.join(dir(index)));
        let (ahead, mut end) = discover::layouts_ahead(cx, layouts(0));
        let mut prefetch = cx.start_ahead(std::iter::empty(), ahead.into_iter()).await?;
        let mut start = 0;
        while start < packages.len() {
            cx.finish_ahead(prefetch).await?;
            let (ahead, next) = discover::layouts_ahead(cx, layouts(end));
            prefetch = cx.start_ahead(std::iter::empty(), ahead.into_iter()).await?;
            for &(_, index) in &packages[start..end] {
                match cx.check::<Resolve>(&(root.clone(), dir(index).to_path_buf())).await {
                    Ok(()) => {
                        resolved.push(dir(index));
                        // Resolution found the domain of each member already, so the patterns select one.
                        package_domains.push(discover::domain(dir(index), &patterns).unwrap_or_default());
                    }
                    Err(mut found) => errors.append(&mut found),
                }
            }
            (start, end) = (end, end + next);
        }
        drop(packages);
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut domains = vec![Domain {
            name: "default".to_owned(),
            requirements: draft.requirements.clone(),
            ..Domain::default()
        }];
        for domain in draft.workspace.iter().flat_map(|workspace| &workspace.domains) {
            if let Some(dir) = &domain.root
                && (!manifest::relative(dir, false)
                    || !resolved
                        .iter()
                        .zip(&package_domains)
                        .any(|(path, &of)| of == domains.len() && path == Path::new(dir)))
            {
                let message = format!(
                    "`domains.{}.root` must name a member directory of this domain",
                    domain.name
                );
                return Err(vec![Diagnostic::error("SR1011", message)]);
            }
            domains.push(Domain {
                root: domain.root.clone(),
                name: domain.name.clone(),
                toolchain: domain.toolchain.clone(),
                target: domain.target.clone(),
                profile: domain.profile.clone(),
                requirements: domain.requirements.clone(),
            });
        }
        let mut settings = draft.settings.clone();
        if draft.package.is_some() {
            settings.generators.clear();
        }
        #[cfg(feature = "toolchain")]
        settings.lints.retain(|lint| !lint.native());
        for patch in &mut settings.patches {
            if !domains.iter().any(|domain| patch.covers(&domain.name)) {
                let message = format!(
                    "the `[patch]` entry `{}` names an unknown domain `{}`",
                    patch.key(),
                    patch.domain.as_deref().unwrap_or_default()
                );
                return Err(vec![Diagnostic::error("SR1003", message)]);
            }
            patch.source.normalize_path(&root.dir);
        }
        Ok(Outline {
            packages: resolved,
            package_domains,
            domains,
            settings,
        })
    }
}

/// A project without its packages' facts, which stay in their `Resolve`
/// nodes: where each package is, the domains, and the root's settings.
#[derive(Debug)]
pub(crate) struct Outline {
    pub(crate) packages: Paths,
    /// The domain of each package, in the order of `packages`. A dependency is in no domain, so its package has none.
    pub(crate) package_domains: Vec<usize>,
    pub(crate) domains: Vec<Domain>,
    pub(crate) settings: Settings,
}

impl Outline {
    /// Native domains share a workspace unless they declare their own root.
    pub(crate) fn workspace(&self, domain: usize) -> usize {
        if self.domains[domain].root.is_some() { domain } else { 0 }
    }

    /// The context of the crates of `domain` for the target `triple`: what names their compiler and their profile. It
    /// is the domain, with the `[target]` entry of the triple when that entry names one of them. The context 0 is that
    /// of the project.
    pub(crate) fn context(&self, domain: usize, triple: &str) -> usize {
        let entry = self.settings.targets.iter().position(|entry| {
            (entry.toolchain.is_some() || entry.profile.is_some())
                && matches!(&entry.condition, Condition::Target(target) if target == triple)
        });
        domain + entry.map_or(0, |at| at + 1) * self.domains.len()
    }

    /// `target`, or `None` when its `[target]` entry names a toolchain: the compiler of the project can lack its facts.
    pub(crate) fn shared<'t>(&self, target: Option<&'t str>) -> Option<&'t str> {
        target.filter(|triple| self.named(self.context(0, triple)).0.is_none())
    }

    /// The context of the crates of `domain` for the target that the domain names.
    pub(crate) fn own(&self, domain: usize) -> usize {
        (self.domains[domain].target.as_ref()).map_or(domain, |triple| self.context(domain, triple))
    }

    /// The context of the project, then those of each lock domain and of each `[target]` entry with a toolchain. Each
    /// custom toolchain comes once.
    pub(crate) fn contexts(&self) -> Vec<usize> {
        let entries = (1..)
            .zip(&self.settings.targets)
            .filter(|(_, entry)| entry.toolchain.is_some());
        let mut contexts: Vec<usize> = (0..self.domains.len()).map(|domain| self.own(domain)).collect();
        contexts.extend(entries.map(|(at, _)| at * self.domains.len()));
        let mut known = FastSet::default();
        contexts.retain(|&context| self.custom(context).is_none() || known.insert(self.named(context).0));
        contexts
    }

    /// The lock domain of `context` and its `[target]` entry.
    fn parts(&self, context: usize) -> (&Domain, Option<&TargetFlags>) {
        let entry = (context / self.domains.len()).checked_sub(1);
        (
            &self.domains[context % self.domains.len()],
            entry.map(|at| &self.settings.targets[at]),
        )
    }

    /// The toolchain and the profile that `context` names, each `None` for that of the request. The `[target]` entry
    /// comes before the domain, because it holds for the crates of one target alone.
    pub(crate) fn named(&self, context: usize) -> (Option<&String>, Option<&String>) {
        let (domain, entry) = self.parts(context);
        (
            (entry.and_then(|entry| entry.toolchain.as_ref())).or(domain.toolchain.as_ref()),
            (entry.and_then(|entry| entry.profile.as_ref())).or(domain.profile.as_ref()),
        )
    }

    /// Whether the crates of `context` build with a named toolchain that is not that of `domain`.
    pub(crate) fn apart(&self, domain: usize, context: usize) -> bool {
        let (toolchain, _) = self.named(context);
        toolchain.is_some() && toolchain != self.named(self.own(domain)).0
    }

    /// The table of the root manifest that names the profile of `context`.
    pub(crate) fn table(&self, context: usize) -> String {
        match self.parts(context) {
            (_, Some(entry)) if entry.profile.is_some() => format!("[target.{}]", entry.condition),
            (domain, _) => format!("[domains.{}]", domain.name),
        }
    }

    /// The custom toolchain that `context` names. `None` for a context with a channel of Rust.
    pub(crate) fn custom(&self, context: usize) -> Option<&toolchain::Custom> {
        let (named, _) = self.named(context);
        let (_, custom) = self.settings.toolchains.iter().find(|(name, _)| Some(name) == named)?;
        Some(custom)
    }

    /// The declared targets of `domain`: `[toolchain] targets`. A project with a target of a custom toolchain has none,
    /// because only the `rustc` of that toolchain knows the target. Nor has such a domain.
    pub(crate) fn targets(&self, domain: usize) -> &[String] {
        let custom = self.settings.targets.iter().any(|entry| entry.toolchain.is_some());
        match &self.settings.toolchain {
            Some(toolchain) if !custom && self.custom(domain).is_none() => &toolchain.targets,
            _ => &[],
        }
    }

    /// Each workspace has one Cargo lock, even when it contains several native domains.
    pub(crate) fn cargo_locks(&self) -> impl Iterator<Item = (usize, String)> {
        self.domains
            .iter()
            .enumerate()
            .filter(|(at, _)| self.workspace(*at) == *at)
            .map(|(at, domain)| (at, domain.cargo_lock()))
    }

    /// A path into another workspace is an external package in the workspace that uses it.
    pub(crate) fn members(&self, domain: usize) -> std::borrow::Cow<'_, Paths> {
        if self.domains.iter().all(|domain| domain.root.is_none()) {
            return std::borrow::Cow::Borrowed(&self.packages);
        }
        let mut paths = Paths::default();
        for (path, &of) in self.packages.iter().zip(&self.package_domains) {
            if self.workspace(of) == self.workspace(domain) {
                paths.push(path);
            }
        }
        std::borrow::Cow::Owned(paths)
    }
}

/// Files that no crate takes, each with the `ui` crate of a case ([`Package::skipped`]).
type SkippedFiles = Vec<(PathBuf, Option<String>)>;

/// Each file of each package of the project at the root that no crate takes, because its name is not UTF-8, relative to
/// the root, with the `ui` crate of a case ([`Package::skipped`]). Its value is small, so a warm build reads it and
/// decodes no package.
#[derive(Debug)]
pub(crate) struct Skipped;

impl Query for Skipped {
    const NAME: &'static str = "Skipped";
    type Key = Root;
    type Value = SkippedFiles;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<SkippedFiles, Failure> {
        let outline = cx.get::<Load>(root).await?;
        let mut skipped = Vec::new();
        for dir in outline.packages.iter() {
            let package = cx.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await?;
            skipped.extend((package.skipped.iter()).map(|(path, set)| (dir.join(path), set.clone())));
        }
        Ok(skipped)
    }
}

/// The warning SR5067 of each file of `files` ([`Skipped`]).
pub(crate) fn skipped_warnings(files: &[(PathBuf, Option<String>)]) -> Vec<Diagnostic> {
    let warning = |(path, set): &(PathBuf, Option<String>)| {
        let cause = match set {
            None => {
                "rustc takes no argument that is not UTF-8, so no crate takes this file, as Cargo takes none".to_owned()
            }
            Some(set) => format!(
                "rustc takes no argument that is not UTF-8, so the `ui` crate `{set}` runs no case of it, as trybuild \
                 runs none"
            ),
        };
        skipped(path, &cause)
    };
    files.iter().map(warning).collect()
}

/// The view's identity: BLAKE3 over the fingerprints of the outline and of
/// every package, so equal identities mean equal views. A warm run reads it
/// from the state file and hashes nothing.
#[derive(Debug)]
struct Identity;

impl Query for Identity {
    const NAME: &'static str = "Identity";
    type Key = Root;
    type Value = B3;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<B3, Failure> {
        let outline = cx.get::<Load>(root).await?;
        let mut identity = Encoder::new(digest::Domain::Fingerprint);
        identity.digest(&cx.fingerprint::<Load>(root).await?);
        for dir in outline.packages.iter() {
            identity.digest(&cx.fingerprint::<Resolve>(&(root.clone(), dir.to_path_buf())).await?);
        }
        Ok(identity.finish())
    }
}

/// One package with workspace defaults applied and every dependency name
/// resolved.
#[derive(Debug)]
pub(crate) struct Resolve;

impl Query for Resolve {
    const NAME: &'static str = "Resolve";
    type Key = (Root, PathBuf);
    type Value = Package;

    async fn compute(cx: &mut Cx<'_>, (root, dir): &(Root, PathBuf)) -> Result<Package, Failure> {
        let draft = lowered(cx, root, dir).await?;
        let Some((draft, package)) = (draft.as_ref().as_ref()).and_then(|draft| Some((draft, draft.package.as_ref()?)))
        else {
            return Err(vec![Diagnostic::error(
                "SR9001",
                "internal error: resolving a manifest with no package",
            )]);
        };
        let mut errors = Vec::new();
        let mut domain = 0;
        if root.workspace {
            match cx.get::<DomainOf>(&(root.native(), dir.clone())).await {
                Ok(found) => domain = *found,
                Err(mut found) => errors.append(&mut found),
            }
        }
        let mut resolver = Resolver { cx, root, dir, domain };
        resolver.package(draft, package, errors).await
    }
}

/// The name and the crates of the package in `dir`, with no look at another package. `None` when the manifest there
/// declares no package. A trial reads `Cargo.toml`, with no lowering.
async fn crates(cx: &mut Cx<'_>, root: &Root, dir: &Path) -> Result<Option<(Sym, Vec<Crate>)>, Failure> {
    if root.trial.is_some() {
        if cargo::load(cx, &root.dir, dir).await?.package.is_none() {
            return Ok(None);
        }
        let key = (Arc::clone(&root.dir), dir.to_path_buf());
        let package = cx.get::<Dependency>(&key).await?;
        return Ok(Some((package.name, package.crates.clone())));
    }
    let draft = lowered(cx, root, dir).await?;
    let Some((draft, package)) = (draft.as_ref().as_ref()).and_then(|draft| Some((draft, draft.package.as_ref()?)))
    else {
        return Ok(None);
    };
    let (mut errors, name) = (Vec::new(), cx.intern(&package.name)?);
    let mut resolver = Resolver {
        cx,
        root,
        dir,
        domain: 0,
    };
    let (_, crates, ..) = resolver.crates((draft, package), &mut errors).await?;
    if errors.is_empty() {
        Ok(Some((name, crates)))
    } else {
        Err(errors)
    }
}

/// Resolves one package's names through the engine, so the package's fact
/// depends only on the members and shared requirements it names.
struct Resolver<'c, 'e> {
    cx: &'c mut Cx<'e>,
    root: &'c Root,
    /// The package's directory, relative to the root.
    dir: &'c Path,
    domain: usize,
}

impl Resolver<'_, '_> {
    /// The directory of the other package named `name`, if there is one.
    async fn member(&mut self, name: &str) -> Result<Option<PathBuf>, Failure> {
        let found = self.cx.get::<MemberDir>(&(self.root.clone(), name.to_owned())).await?;
        Ok(found.as_ref().clone().filter(|dir| dir != self.dir))
    }

    /// What the other package named `name` offers its dependents.
    async fn offers(&mut self, name: &str) -> Result<Option<Value<Offers>>, Failure> {
        let Some(dir) = self.member(name).await? else {
            return Ok(None);
        };
        Ok(Some(self.cx.get::<OffersOf>(&(self.root.clone(), dir)).await?))
    }

    /// The shared requirement named `name` in the package's domain.
    async fn shared(&mut self, name: &str) -> Result<Option<Requirement>, Failure> {
        if !self.root.workspace {
            return Ok(None);
        }
        let key = (self.root.native(), self.domain, name.to_owned());
        Ok((*self.cx.get::<Shared>(&key).await?).clone())
    }

    /// For help: the names that a dependency could mean, other than crates, in
    /// source order (other packages, then shared requirements). Also where
    /// shared requirements are written. `None` for a lone package.
    async fn suggestions(&mut self) -> Result<(Vec<String>, Option<String>), Failure> {
        let index = self.cx.get::<MemberIndex>(self.root).await?;
        let mut names: Vec<String> = {
            let interned = self.cx.names().read();
            (index.names.iter().zip(index.dirs.iter()))
                .filter(|&(_, dir)| dir != self.dir)
                .map(|(&name, _)| interned.text(name).to_owned())
                .collect()
        };
        if !self.root.workspace {
            return Ok((names, None));
        }
        let draft = root_draft(self.cx, &self.root.native()).await?;
        let Some(draft) = draft.as_ref() else {
            return Ok((names, None));
        };
        let interned = self.cx.names().read();
        names.extend(
            shared(draft, self.domain)
                .iter()
                .map(|requirement| interned.text(requirement.name).to_owned()),
        );
        drop(interned);
        let table = match self.domain.checked_sub(1) {
            None => "`[workspace.deps]` in subrosa.toml".to_owned(),
            Some(index) => {
                let domains = draft.workspace.iter().flat_map(|workspace| &workspace.domains);
                let name = domains.clone().nth(index).map_or("", |domain| domain.name.as_str());
                format!("`[domains.{name}].deps` in subrosa.toml")
            }
        };
        Ok((names, Some(table)))
    }

    /// Adds to `crates` the cases of the `ui` crate `set`: a crate of kind `ui` for each file of `fail`, and
    /// a test with no harness for each file of `pass`. Each case takes the path of its file from the package as its
    /// name, which no crate name can be, and the `requires`, the `ignore`, and the edition of the set, else `edition`.
    /// It exists where the `when` of the set and that of its pattern hold. A file of two patterns of the set is one case,
    /// which exists where either holds. SR1003 for a path with no `*` that names no file, and for a file that another
    /// `ui` crate of the package names. A file or a directory that a pattern takes whose name is not UTF-8 holds no case,
    /// as trybuild runs none, and goes to `skipped` with the name of the set (SR5067). SR1004 for a set with no pattern. A set with `replaces` adds the test that it
    /// replaces to `replaced`. SR1003 when its crate is no library, binary, or test crate
    /// with the libtest harness of the package, and when another `ui` crate replaces the same test.
    async fn cases(
        &mut self,
        draft: &Draft,
        set: &CrateDecl,
        edition: Edition,
        (crates, replaced, errors): (&mut Vec<Crate>, &mut Vec<Replaced>, &mut Vec<Diagnostic>),
        skipped: &mut SkippedFiles,
    ) -> Result<(), Failure> {
        if set.fail.is_empty() && set.pass.is_empty() {
            let message = format!("crate `{}` of kind `ui` needs `fail` or `pass`", set.name());
            errors.push(draft.error("SR1004", set.span, message, "declared here"));
        }
        let requires = syms(&mut self.cx.names().write(), &set.requires).map_err(resource)?;
        let set_name = self.cx.intern(set.name())?;
        // The place of the first crate of each name, so that each case finds its crate at once.
        let mut places: FastMap<Sym, usize> = FastMap::default();
        for (at, krate) in crates.iter().enumerate() {
            places.entry(krate.name).or_insert(at);
        }
        for (kind, key, patterns) in [(CrateKind::Ui, "fail", &set.fail), (CrateKind::Test, "pass", &set.pass)] {
            for (pattern, span, when) in patterns {
                // Both conditions hold where the case exists.
                let when = match (&set.when, when) {
                    (Some(Condition::Cfg(set)), Some(Condition::Cfg(own))) => {
                        Some(Condition::Cfg(Predicate::All(vec![set.clone(), own.clone()])))
                    }
                    (set, own) => own.as_ref().or(set.as_ref()).cloned(),
                };
                let mut walk = CaseWalk::new(pattern);
                while walk.step(self.cx, &self.root.dir.join(self.dir)).await? {}
                let (files, odd) = walk.files();
                skipped.extend(odd.into_iter().map(|odd| (odd, Some(set.name().to_owned()))));
                for path in &files {
                    self.cx.cooperate().await;
                    let named = self.cx.intern(path)?;
                    match places.get(&named).and_then(|&at| crates.get_mut(at)) {
                        Some(known) if known.set == Some(set_name) => {
                            known.when = match (known.when.take(), &when) {
                                (Some(Condition::Cfg(known)), Some(Condition::Cfg(own))) => {
                                    Some(Condition::Cfg(Predicate::Any(vec![known, own.clone()])))
                                }
                                _ => None,
                            };
                            continue;
                        }
                        Some(known) => {
                            let other = self.cx.names().read().text(known.set.unwrap_or(known.name)).to_owned();
                            let message = format!(
                                "the file `{path}` is a case of crate `{}` and of crate `{other}`",
                                set.name()
                            );
                            errors.push(draft.error("SR1003", *span, message, "a case of this pattern"));
                            continue;
                        }
                        None => {}
                    }
                    places.insert(named, crates.len());
                    crates.push(Crate {
                        name: named,
                        kind,
                        crate_types: CrateTypes::default(),
                        path: named,
                        edition: set.edition.unwrap_or(edition),
                        discovered: false,
                        harness: false,
                        requires: requires.clone(),
                        test: true,
                        doctest: false,
                        doc: false,
                        set: Some(set_name),
                        when: when.clone(),
                        ignore: set.ignore.clone(),
                    });
                }
                // A pattern with `*` that names no file holds no case, as in trybuild.
                if files.is_empty() && !pattern.contains('*') {
                    let message = format!(
                        "the pattern `{pattern}` of `{key}` of crate `{}` names no file",
                        set.name()
                    );
                    errors.push(draft.error("SR1003", *span, message, "no file"));
                }
            }
        }
        let Some((krate, test, span)) = &set.replaces else {
            return Ok(());
        };
        let named = self.cx.intern(krate)?;
        let other = replaced
            .iter()
            .find(|other| other.krate == named && other.test == *test);
        if !crates.iter().any(|known| known.name == named && known.libtest()) {
            let message = format!(
                "`replaces` of crate `{}` names `{krate}`, which is no library, binary, or test crate with the libtest \
                 harness of the package",
                set.name()
            );
            errors.push(draft.error("SR1003", *span, message, "no crate that runs tests of libtest"));
        } else if let Some(other) = other {
            let other = self.cx.names().read().text(other.ui).to_owned();
            let message = format!(
                "crate `{other}` and crate `{}` of kind `ui` replace one test: `{test}` of crate `{krate}`",
                set.name()
            );
            errors.push(draft.error("SR1003", *span, message, "a test that another crate replaces"));
        } else {
            let cfg = |when: &Option<Condition>| match when {
                Some(Condition::Cfg(predicate)) => Some(predicate.clone()),
                _ => None,
            };
            let entries = |patterns: &[(String, Span, Option<Condition>)]| {
                (patterns.iter())
                    .map(|(pattern, _, when)| (pattern.clone(), cfg(when)))
                    .collect()
            };
            let mut requires: Vec<String> = set.requires.iter().map(|(feature, _)| feature.clone()).collect();
            requires.sort();
            requires.dedup();
            replaced.push(Replaced {
                ui: set_name,
                krate: named,
                test: test.clone(),
                set: CaseSet {
                    fail: entries(&set.fail),
                    pass: entries(&set.pass),
                    requires,
                    when: cfg(&set.when),
                    ignore: cfg(&set.ignore),
                },
            });
        }
        Ok(())
    }

    /// Configures `crates`, the discovered crates of `package`, with its crate declarations. A declaration configures
    /// the discovered crate of its name, and of its kind when it gives one. The other declarations come after, and none
    /// takes over a configured file. So their order does not change the crates. Gives each declaration of a `ui` set.
    async fn configure<'p>(
        &mut self,
        (draft, package): (&Draft, &'p PackageDraft),
        edition: Edition,
        crates: &mut Vec<Crate>,
        errors: &mut Vec<Diagnostic>,
    ) -> Result<Vec<&'p CrateDecl>, Failure> {
        let mut configured: Vec<(Sym, &str)> = Vec::new();
        let mut others = Vec::new();
        for decl in &package.crates {
            self.cx.cooperate().await;
            let name = self.cx.intern(decl.name())?;
            // Without a kind, a declaration configures each discovered crate of its name. With one, it finds one.
            let found: Vec<usize> = (crates.iter().enumerate())
                .filter(|(_, krate)| krate.name == name && decl.matches(krate.kind))
                .map(|(index, _)| index)
                .collect();
            let Some(&first) = found.first() else {
                others.push((decl, name));
                continue;
            };
            for &index in &found {
                let found = &mut crates[index];
                found.kind = decl.kind.first().copied().unwrap_or(found.kind);
                found.edition = decl.edition.unwrap_or(found.edition);
                if let Some(path) = &decl.path
                    && self.cx.intern(path)? != found.path
                {
                    let discovered = self.cx.names().read().text(found.path).to_owned();
                    let message = format!("crate `{}` is discovered at `{discovered}`", decl.name());
                    errors.push(draft.error("SR1003", decl.span, message, "a different path"));
                }
                configured.push((found.path, decl.name()));
            }
            // Each further kind builds the same root.
            let more: Vec<Crate> = (decl.kind.iter().skip(1))
                .map(|&kind| Crate {
                    kind,
                    discovered: false,
                    ..crates[first].clone()
                })
                .collect();
            crates.extend(more);
        }
        let mut sets = Vec::new();
        for (decl, name) in others {
            self.cx.cooperate().await;
            if decl.kind == [CrateKind::Ui] {
                sets.push(decl);
            } else if !decl.kind.is_empty()
                && let Some(path) = &decl.path
            {
                // A declared crate takes over the file that discovery found at its path.
                let file = self.cx.intern(path)?;
                if let Some((_, owner)) = configured.iter().find(|(configured, _)| *configured == file) {
                    let message = format!(
                        "crate `{}` takes over `{path}`, which crate `{owner}` configures",
                        decl.name()
                    );
                    errors.push(draft.error("SR1003", decl.span, message, "a configured file"));
                    continue;
                }
                crates.retain(|krate| !(krate.discovered && krate.path == file));
                for &kind in &decl.kind {
                    crates.push(Crate {
                        name,
                        kind,
                        crate_types: CrateTypes::default(),
                        path: file,
                        edition: decl.edition.unwrap_or(edition),
                        discovered: false,
                        harness: false,
                        requires: Vec::new(),
                        test: false,
                        doctest: false,
                        doc: false,
                        set: None,
                        when: None,
                        ignore: None,
                    });
                }
            } else if !self.root.deps {
                let message = format!("crate `{}` needs `kind` and `path`", decl.name());
                errors.push(draft.error("SR1004", decl.span, message, "declared here"));
            }
        }
        Ok(sets)
    }

    /// Gives each crate of `crates` the settings of its declaration in `package`: its crate types, its harness, and
    /// whether it runs tests and doctests, has docs, and requires features.
    async fn settle_crates(
        &mut self,
        (draft, package): (&Draft, &PackageDraft),
        crates: &mut [Crate],
        errors: &mut Vec<Diagnostic>,
    ) -> Result<(), Failure> {
        for krate in crates.iter_mut() {
            self.cx.cooperate().await;
            let name = self.cx.names().read().text(krate.name).to_owned();
            let decl = (package.crates.iter()).find(|decl| decl.name() == name && decl.matches(krate.kind));
            if let Some(decl) = decl
                && let Some(types) = &decl.crate_types
            {
                match krate.kind {
                    CrateKind::Example if types.0 == ["bin"] => {}
                    CrateKind::Example => krate.crate_types.clone_from(types),
                    CrateKind::Lib if types.rust_only() => {
                        krate.crate_types.clone_from(types);
                    }
                    CrateKind::Lib => errors.push(draft.error(
                        "SR1003",
                        decl.span,
                        "a Rust library takes `lib`, `rlib`, or `dylib` in `crate-type`".to_owned(),
                        "invalid crate type",
                    )),
                    _ if decl.kind.contains(&CrateKind::Lib) && krate.kind.is_library() => {}
                    _ => {
                        let message = format!(
                            "crate `{name}` of kind `{}` cannot take `crate-type`",
                            krate.kind.as_str()
                        );
                        errors.push(draft.error("SR1003", decl.span, message, "invalid crate type"));
                    }
                }
            }
            let tested = matches!(krate.kind, CrateKind::Test | CrateKind::Bench);
            krate.harness = krate.kind == CrateKind::Test;
            if let Some((harness, span)) = decl.and_then(|decl| decl.harness) {
                krate.harness = harness;
                if !tested {
                    let message = format!("crate `{name}` is not a test or bench, so it has no harness");
                    errors.push(draft.error("SR1003", span, message, "not a test or bench"));
                }
            }
            (krate.test, krate.doctest) = (krate.kind.tests(), krate.doctests());
            if let Some((test, span)) = decl.and_then(|decl| decl.test) {
                krate.test = test;
                if !krate.kind.testable() {
                    let message = match krate.kind {
                        CrateKind::Fuzz => {
                            format!("only a word such as `kind:fuzz` runs a fuzz crate, so `{name}` takes no `test`")
                        }
                        kind => format!("`sr test` runs no {} crate, so `{name}` takes no `test`", kind.as_str()),
                    };
                    errors.push(draft.error("SR1003", span, message, "not a crate that runs tests"));
                }
            }
            // The library of a declaration of several kinds takes its `doctest`, as the library of a Cargo `[lib]` does.
            if let Some((doctest, span)) = decl.and_then(|decl| decl.doctest) {
                let library = decl.is_some_and(|decl| decl.kind.iter().any(|kind| kind.doctests()));
                if krate.kind.doctests() {
                    krate.doctest = doctest && krate.doctests();
                } else if !library {
                    let message = format!("crate `{name}` is not a library, so it has no doctests");
                    errors.push(draft.error("SR1003", span, message, "not a library"));
                }
            }
            krate.doc = krate.kind.documented();
            if let Some((doc, span)) = decl.and_then(|decl| decl.doc) {
                let documented = decl.is_some_and(|decl| decl.kind.iter().any(|kind| kind.documented()));
                if krate.kind.documented() {
                    krate.doc = doc;
                } else if !documented {
                    let message = format!(
                        "`sr doc` documents no {} crate, so `{name}` takes no `doc`",
                        krate.kind.as_str()
                    );
                    errors.push(draft.error("SR1003", span, message, "not a crate that `sr doc` documents"));
                }
            }
            let Some(decl) = decl.filter(|decl| !decl.requires.is_empty()) else {
                continue;
            };
            if krate.kind.rust_library() || krate.kind == CrateKind::Build {
                let message = format!("crate `{name}` always builds, so it cannot require features");
                errors.push(draft.error("SR1003", decl.span, message, "always built"));
            }
            krate.requires = syms(&mut self.cx.names().write(), &decl.requires).map_err(resource)?;
        }
        Ok(())
    }

    /// The dependencies of `package`, each with the target of its entry.
    async fn deps(
        &mut self,
        (draft, package): (&Draft, &PackageDraft),
        crates: &[Crate],
        errors: &mut Vec<Diagnostic>,
    ) -> Result<Vec<Dep>, Failure> {
        let mut deps: Vec<Dep> = Vec::new();
        // The place in `deps` of the first entry of each array of entries, by its key: each entry takes one source.
        let mut first: Vec<(Span, usize)> = Vec::new();
        for dep in &package.uses {
            self.cx.cooperate().await;
            let Some(mut target) = self.target((draft, &package.name), dep, crates, errors).await? else {
                continue;
            };
            if let Target::External(written) = &mut target {
                written.source.normalize_path(&self.root.dir);
            }
            match first.iter().find(|(span, _)| *span == dep.span) {
                Some(&(_, earlier)) if !same_source(&deps[earlier].target, &target) => {
                    let message = format!("the entries of `{}` name more than one source", dep.name);
                    let error = draft.error("SR1003", dep.span, message, "more than one source");
                    errors.push(error.help("give each entry of a dependency the same source"));
                }
                Some(_) => {}
                None => first.push((dep.span, deps.len())),
            }
            self.requests(draft, package, dep, &target, errors).await?;
            // The crate of the declaration that wrote the entry.
            let decl = dep
                .krate
                .as_ref()
                .and_then(|name| package.crates.iter().find(|decl| &decl.key == name));
            let krate = match decl {
                Some(decl) => Some((self.cx.intern(decl.name())?, decl)),
                None => None,
            };
            let (mut features, cfg) = {
                let mut names = self.cx.names().write();
                let features = syms(&mut names, &dep.features).map_err(resource)?;
                (features, syms(&mut names, &dep.cfg).map_err(resource)?)
            };
            let mut spec = dep.spec.clone();
            // A use of a shared requirement takes its features, then its own, and its own `default-features`, else
            // that of the shared requirement.
            if let Target::External(written) = &target
                && written.shared
            {
                let own = std::mem::take(&mut features);
                features = written.features.clone();
                features.extend(own.into_iter().filter(|feature| !written.features.contains(feature)));
                spec.default_features = (dep.default_features).or(written.default_features).unwrap_or(true);
            }
            let spec = DepSpec { features, cfg, ..spec };
            let index = krate.and_then(|(name, decl)| {
                (crates.iter()).position(|krate| krate.name == name && decl.matches(krate.kind))
            });
            deps.push(Dep {
                name: self.cx.intern(&dep.name)?,
                class: dep.class,
                krate: index.and_then(|index| u32::try_from(index).ok()),
                target,
                spec: (spec != DEFAULT_SPEC).then(|| Box::new(spec)),
            });
        }
        Ok(deps)
    }

    /// The effective values of `package` and its crates, from its manifest, its directories and the defaults of the
    /// workspace. No other package takes part. Also gives each test that a `ui` crate replaces, and each skipped file.
    async fn crates(
        &mut self,
        (draft, package): (&Draft, &PackageDraft),
        errors: &mut Vec<Diagnostic>,
    ) -> Result<(Fields, Vec<Crate>, Vec<Replaced>, SkippedFiles), Failure> {
        let (root, kinds) = (self.root, package.discover.as_deref());
        let layout = if root.deps {
            let build = (package.uses.iter()).any(|dep| dep.class == DepClass::Build);
            discover::manifest_layout(self.cx.names(), &package.name, kinds, build).map(|crates| (crates, Vec::new()))
        } else {
            let settings = (package.discover.clone(), package.cargo_tests);
            let key = (root.dir.join(self.dir), package.name.clone(), settings);
            self.cx.get::<Layout>(&key).await.map(|layout| (*layout).clone())
        };
        let (mut crates, skipped) = match layout {
            Ok(layout) => layout,
            Err(mut found) => {
                errors.append(&mut found);
                return Err(std::mem::take(errors));
            }
        };
        let mut skipped = skipped.into_iter().map(|path| (path, None)).collect();
        let fields = match root.workspace {
            true => package.fields.or(&*self.cx.get::<Defaults>(&root.native()).await?),
            false => package.fields.or(&Fields::default()),
        };
        let edition = fields.edition.unwrap_or(Edition::E2024);
        for krate in &mut crates {
            krate.edition = edition;
        }
        let sets = self.configure((draft, package), edition, &mut crates, errors).await?;
        self.settle_crates((draft, package), &mut crates, errors).await?;
        let mut replaced = Vec::new();
        // The cases of a `ui` crate are files, which a root read from its manifests does not list.
        for set in sets.into_iter().filter(|_| !self.root.deps) {
            self.cases(draft, set, edition, (&mut crates, &mut replaced, errors), &mut skipped)
                .await?;
        }
        Ok((fields, crates, replaced, skipped))
    }

    /// One package's effective values, crates, and resolved dependencies.
    async fn package(
        &mut self,
        draft: &Draft,
        package: &PackageDraft,
        mut errors: Vec<Diagnostic>,
    ) -> Result<Package, Failure> {
        let (fields, crates, replaced, skipped) = self.crates((draft, package), &mut errors).await?;
        if let Some((name, span)) = package.default_run
            && !self.root.deps
            && !(crates.iter()).any(|krate| krate.kind == CrateKind::Bin && krate.name == name)
        {
            let name = self.cx.names().read().text(name).to_owned();
            let message = format!("`default-run` names `{name}`, which is no binary of `{}`", package.name);
            errors.push(draft.error("SR1003", span, message, "no such binary"));
        }
        let publish = match fields.publish {
            cargo::Field::Inherited => Some(Vec::new()),
            cargo::Field::Own(publish) => publish.registries(),
        };
        if publish.as_ref().is_none_or(|names| !names.is_empty()) {
            publishable(draft, package, &crates, &mut errors);
        }
        let deps = self.deps((draft, package), &crates, &mut errors).await?;
        if !errors.is_empty() {
            return Err(errors);
        }
        // A member with no `readme` has the readme that Cargo finds where its manifest names none.
        let readme = match fields.readme {
            Some(readme) => readme,
            None => cargo::readme(self.cx, &self.root.dir.join(self.dir)).await?,
        };
        Ok(Package {
            name: self.cx.intern(&package.name)?,
            dir: self.dir.to_path_buf(),
            generators: draft.settings.generators.clone(),
            links: package.links,
            default_run: package.default_run.map(|(name, _)| name),
            version: fields.version.map(Box::new),
            publish,
            edition: fields.edition.unwrap_or(Edition::E2024),
            rust_version: fields.rust_version,
            license: fields.license,
            description: fields.description,
            repository: fields.repository,
            homepage: fields.homepage,
            documentation: fields.documentation,
            keywords: fields.keywords.unwrap_or_default(),
            categories: fields.categories.unwrap_or_default(),
            include: fields.include.unwrap_or_default(),
            exclude: fields.exclude.unwrap_or_default(),
            readme,
            license_file: fields.license_file,
            metadata: fields.metadata,
            crates,
            deps,
            features: package.features.clone(),
            feature_groups: package.feature_groups.clone(),
            cfgs: package.cfgs.clone(),
            lints: package.lints.iter().filter(|lint| !lint.native()).cloned().collect(),
            apart: package.apart,
            feature_policy: package.feature_policy.clone(),
            test_policy: package.test_policy.clone(),
            target_policy: package.target_policy.clone(),
            replaced,
            skipped,
        })
    }

    /// Checks what `dep` requests of its target. The first entry of a name also checks each `x/f` of the features:
    /// - A crate of the same package has no features of its own. A test dependency on it names features of the package.
    /// - A member has each feature requested of it.
    /// - The package of the target declares each `cfg`.
    ///
    /// Registry targets are checked when they are resolved.
    async fn requests(
        &mut self,
        draft: &Draft,
        package: &PackageDraft,
        dep: &Use,
        target: &Target,
        errors: &mut Vec<Diagnostic>,
    ) -> Result<(), Failure> {
        let first =
            (package.uses.iter().find(|entry| entry.name == dep.name)).is_some_and(|entry| std::ptr::eq(entry, dep));
        let forwarded = (package.refs.iter())
            .filter(|reference| first && reference.name == dep.name)
            .filter_map(|reference| Some((reference.feature.as_ref()?, reference.span)));
        let features: Vec<_> = (dep.features.iter().map(|(feature, span)| (feature, *span)))
            .chain(forwarded)
            .collect();
        if features.is_empty() && dep.cfg.is_empty() {
            return Ok(());
        }
        let member;
        let local;
        let owner = match target {
            &Target::Member(name) => {
                let name = self.cx.names().read().text(name).to_owned();
                let Some(owner) = self.offers(&name).await? else {
                    return Ok(());
                };
                member = owner;
                &*member
            }
            Target::Crate(_) => {
                local = Offers::of(package, self.cx.names()).map_err(resource)?;
                &local
            }
            Target::External(_) => return Ok(()),
        };
        let names = self.cx.names().read();
        let bare = matches!(target, Target::Crate(_)) && dep.class != DepClass::Test;
        errors.extend(features.into_iter().filter_map(|(feature, span)| match bare {
            true => Some(crateless(draft, &dep.name, span)),
            false => missing_feature(draft, &names, owner, feature, span),
        }));
        let owner_name = names.text(owner.name);
        for (cfg, span) in &dep.cfg {
            let Some(message) = undeclared(owner_name, &owner.cfgs, cfg, &names) else {
                continue;
            };
            let error = draft.error("SR1014", *span, message, "undeclared");
            let (name, value) = setting(cfg).unwrap_or((cfg, None));
            errors.push(match owner.cfgs.iter().any(|cfg| names.text(cfg.name) == name) {
                true => error,
                false => error.help(format!(
                    "declare `{}` in the `[cfg]` of `{owner_name}`",
                    declaration((name, value))
                )),
            });
        }
        Ok(())
    }

    /// Resolves a dependency to exactly one target.
    /// A dependency written with a requirement is external. A bare name is a
    /// crate of the same package `package`, that package for its library, a member, or a shared requirement. If there
    /// is no single target, pushes the diagnostic and returns `None`.
    async fn target(
        &mut self,
        (draft, package): (&Draft, &str),
        dep: &Use,
        crates: &[Crate],
        errors: &mut Vec<Diagnostic>,
    ) -> Result<Option<Target>, Failure> {
        let name = dep.lookup.as_str();
        let symbol = self.cx.intern(name)?;
        // An artifact entry can name a binary of this package. Other entries link only library crates.
        let library =
            |krate: &Crate| krate.kind.is_library() || (dep.spec.artifact.is_some() && krate.kind == CrateKind::Bin);
        let krate = (crates.iter().position(|krate| krate.name == symbol && library(krate))).or_else(|| {
            crates
                .iter()
                .position(|krate| name == package && krate.kind.is_library())
        });
        let member = self.member(name).await?.is_some();
        let mut fail = |code, message: String, help: String| {
            errors.push(draft.error(code, dep.span, message, "here").help(help));
            Ok(None)
        };
        if let Some(requirement) = &dep.requirement {
            // A written source names that source. A version alone does not leave the workspace.
            if (krate.is_some() || member) && !dep.sourced {
                return fail(
                    "SR1007",
                    format!("`{name}` is part of this workspace, so it takes no version"),
                    format!("name it with `{name} = true`, or write the source of the other package"),
                );
            }
            return Ok(Some(Target::External(Box::new(requirement.clone()))));
        }
        if dep.sourced {
            return if member {
                Ok(Some(Target::Member(symbol)))
            } else {
                fail(
                    "SR1006",
                    format!("no workspace member is named `{name}`"),
                    "name a package listed in the workspace members".to_owned(),
                )
            };
        }
        let mut hits = Vec::new();
        if let Some(index) = krate {
            hits.push((Target::Crate(index), "a crate of this package"));
        }
        if member {
            hits.push((Target::Member(symbol), "a workspace member"));
        }
        if let Some(requirement) = self.shared(name).await? {
            hits.push((Target::External(Box::new(requirement)), "a shared requirement"));
        }
        match hits.as_slice() {
            [] => {
                let (others, table) = self.suggestions().await?;
                let interned = self.cx.names().read();
                // In source order, so equally close names always suggest the same one.
                let names = (crates.iter().filter(|krate| library(krate)))
                    .map(|krate| interned.text(krate.name))
                    .chain(others.iter().map(String::as_str));
                let help = match (closest(name, names), table) {
                    (Some(close), _) => format!("did you mean `{close}`?"),
                    (None, Some(table)) => {
                        format!("write a version (`{name} = \"<version>\"`), or share one in {table}")
                    }
                    (None, None) => format!("write a version: `{name} = \"<version>\"`"),
                };
                fail(
                    "SR1006",
                    format!("no crate, member, or shared requirement is named `{name}`"),
                    help,
                )
            }
            [(target, _)] => Ok(Some(target.clone())),
            _ => {
                let found: Vec<&str> = hits.iter().map(|(_, what)| *what).collect();
                fail(
                    "SR1006",
                    format!("`{name}` names {}", found.join(" and ")),
                    format!(
                        "write `{{ member = {} }}` for a workspace member, or name the dependency source",
                        crate::format::toml::quote(name)
                    ),
                )
            }
        }
    }
}

/// Reports SR1012 for a publishable package with several libraries.
fn publishable(draft: &Draft, package: &PackageDraft, crates: &[Crate], errors: &mut Vec<Diagnostic>) {
    let libraries = crates
        .iter()
        .filter(|krate| matches!(krate.kind, CrateKind::Lib | CrateKind::ProcMacro))
        .count();
    if libraries > 1 {
        let message = format!("`{}` is publishable but has {libraries} library crates", package.name);
        errors.push(
            draft
                .error("SR1012", package.span, message, "publishable package")
                .help("publish each library as its own package, or keep this package private"),
        );
    }
}

/// Why package `owner`, with declarations `cfgs`, cannot take `cfg` from a dependency's `cfg` list (SR1014): it declares
/// no such name, or not with this value. `None` when it declares it.
pub(crate) fn undeclared(owner: &str, cfgs: &[Cfg], cfg: &str, names: &Interner) -> Option<String> {
    let (name, value) = setting(cfg).unwrap_or((cfg, None));
    let Some(declared) = cfgs.iter().find(|cfg| names.text(cfg.name) == name) else {
        return Some(format!("`{owner}` declares no cfg `{name}`"));
    };
    let mut values = declared.values.iter().map(|&value| names.text(value));
    match value {
        None => (values.next())
            .map(|known| format!("cfg `{name}` of `{owner}` takes a value, such as `{name}=\"{known}\"`")),
        Some(_) if declared.values.is_empty() => Some(format!("cfg `{name}` of `{owner}` takes no value")),
        Some(value) => (!values.any(|known| known == value))
            .then(|| format!("cfg `{name}` of `{owner}` declares no value `{value}`")),
    }
}

/// SR1013 when `member` has no feature `feature`.
fn missing_feature(draft: &Draft, names: &Interner, member: &Offers, feature: &str, span: Span) -> Option<Diagnostic> {
    let features = || member.features.iter().map(|&feature| names.text(feature));
    if features().any(|name| name == feature) {
        return None;
    }
    let message = format!("member `{}` has no feature `{feature}`", names.text(member.name));
    let error = draft.error("SR1013", span, message, "no such feature");
    Some(match closest(feature, features()) {
        Some(close) => error.help(format!("did you mean `{close}`?")),
        None => error,
    })
}

/// The manifest checks the package name of each active entry. Here the shared sources are known too.
fn same_source(a: &Target, b: &Target) -> bool {
    match (a, b) {
        (Target::External(a), Target::External(b)) => a.source == b.source,
        _ => a == b,
    }
}

/// SR1013 for a feature requested of `name`, a crate of the same package.
fn crateless(draft: &Draft, name: &str, span: Span) -> Diagnostic {
    let message = format!("`{name}` is a crate of this package, which has no features of its own");
    draft
        .error("SR1013", span, message, "a crate")
        .help("features belong to packages: name this package's own features instead")
}

#[cfg(test)]
mod tests;
