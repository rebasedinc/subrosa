//! Unit derivation: each crate that a request builds, in each context that it builds in, with its
//! features and the cause of each. A third-party package takes one feature set for each domain.

use std::{
    borrow::Cow,
    collections::hash_map,
    convert::Infallible,
    fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::profile::{self, Class, Codegen, OnTarget};
use crate::{
    diagnostic::Diagnostic,
    digest::{self, B3, Hashing},
    engine::{Cx, Failure, Query, Value, inputs::FileDigest, resource},
    exec::{Built, Report},
    format::{
        cfg::{Class as CfgClass, Condition, class, setting},
        semver::Version,
        state::{Persist, Writer},
    },
    model::{
        BitSet, Csr, Id, Interner, Names, Sym,
        hash::{FastMap, FastSet},
    },
    project::{
        Artifacts, Crate, CrateKind, Dep, DepClass, Dependency, DependencyFile, Edition, Entry, Generator, Load,
        NamedCompiler, Outline, Package, Profile, ProgramProfile, ReplacedTests, Resolve, Root, Selected, Source,
        THIRD_PARTY, Target as DepTarget, ambiguous, config::Settings, display, inside, registry, undeclared,
        unreplaced,
    },
    resolve::{self, Bound, Owner, Solved},
    source::{Acquired, CargoHome, Origins, Tree, Trees},
    sys::{fs::slashed, rt},
    toolchain::{self, Facts, Mode, Sanitizer, Selection},
};

/// What a plan builds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The independently locked host tool requested by `sr tool`.
    pub tool: Option<String>,
    /// Explicit root packages, by name. An empty list uses the scope of `project_defaults`.
    pub packages: Vec<String>,
    /// Whether an empty package list selects the root manifest's default members.
    pub project_defaults: bool,
    /// The kinds of the root crates. `Lib` takes the library of each root package one time. `Test` also takes the test
    /// harness of the library and of each binary.
    pub kinds: Vec<CrateKind>,
    /// Whether `Lib` takes the library in each of its kinds, as a build does.
    pub each_kind: bool,
    /// The names of the root crates. Empty takes each crate of the root kinds.
    /// For tests each `package/bin` names a fixture to build with its own feature resolution.
    pub crates: Vec<String>,
    /// The target triple. `None` builds for the host.
    pub target: Option<String>,
    /// The profile.
    pub profile: String,
    /// Features of the root packages: `f` for each root package that declares it, or `package/f`. A package can declare
    /// any count of them, so a query key holds the digest of the list. `FeatureNames` gives the names of a list that
    /// is not empty.
    pub features: Listed<String>,
    /// Each feature of the root packages.
    pub all_features: bool,
    /// Whether `default` applies to the root packages.
    pub default_features: bool,
    /// Whether third-party packages take only what the request enables.
    pub isolated: bool,
    /// Whether it builds the fixtures of tests. Each third-party package then takes its features in a test run of the
    /// default members, whatever this run selects. So that run compiles one variant for both.
    pub fixtures: bool,
    /// Whether it is a request of `sr test`: the plan holds the doctests of the library of each root
    /// package (`Units::doctests`), and that library is a root in the dev scope too. The plan also checks each test that
    /// a `ui` crate replaces, and holds no test harness of a crate whose each test a `ui` crate replaces.
    pub tests: bool,
    /// Whether the request builds once, so no edit loop follows it. A context that a check adds to the contexts of its
    /// command builds once: a policy context of `sr check --all-contexts`, of the policy, or of `sr ci`, or an MSRV
    /// context ([`contexts`](fn@super::contexts)). So does each request while the variable `CI` is `true`. Its first-party
    /// units compile with no incremental slot.
    pub once: bool,
    /// The root units that a selection keeps, each with its input closure. The plan of the request with
    /// no selection decides each context. `None` keeps each unit.
    pub selected: Option<Kept>,
    /// The `rust-version` of an MSRV context: the request builds with the exact stable compiler of that
    /// release and binds each edge in the solution `msrv <bound>` of each lock. `None` takes the build toolchain and
    /// the `default` solution.
    pub msrv: Option<Version>,
    /// The sanitizer of `--sanitize`: each unit of the target role takes `-Zsanitizer=<kind>`, and the
    /// request builds with the toolchain of the `nightly` role.
    pub sanitizer: Option<Sanitizer>,
    /// What `sr doc` documents, or `None` for each other command.
    pub docs: Option<Docs>,
    /// Whether the request builds only the third-party units that its first-party units need, as `sr build --deps`
    /// builds them (`Units::third_party`). Its root reads the manifests alone (`Root::deps`).
    pub deps: bool,
}

/// What `sr doc` documents. The key of the plan of a request leaves it out (`Plan::key`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Docs {
    /// The packages whose crates it documents in place. Empty takes each member.
    pub packages: Vec<String>,
    /// Whether it documents each library that a documented crate links: no `--no-deps`.
    pub deps: bool,
    /// Whether each root crate documents its private items: `--document-private-items`.
    pub private: bool,
}

impl Docs {
    /// Whether the request documents in place the crates of the package `package`: a package that it names, or each
    /// member when it names none.
    pub(crate) fn names(&self, package: &str) -> bool {
        self.packages.is_empty() || self.packages.iter().any(|name| name == package)
    }
}

/// A list that a request holds, and that each query key of the request holds as one digest: the fingerprint of the
/// list. So the size of a key does not follow the count of the items (SR0013). A record of the request gives the
/// items: `KeptIds` the IDs of a selection, and `FeatureNames` the features.
#[derive(Clone)]
pub struct Listed<T> {
    /// The fingerprint of the list: the digest of its state encoding in the domain of an engine value
    /// (`Domain::Fingerprint`). The list is the value of its record, and the engine takes its fingerprint so.
    pub(super) digest: B3,
    /// The items, in a list that a command made. A key that the engine reads from its state holds none.
    pub(super) items: Option<Arc<[T]>>,
}

/// The root units that a selection keeps, by their IDs.
pub type Kept = Listed<B3>;

impl<T: Persist> Listed<T> {
    /// The list of `items`.
    #[must_use]
    pub fn new(items: Vec<T>) -> Self {
        let mut e = Writer::into(Hashing::new(digest::Domain::Fingerprint));
        items.encode(&mut e);
        Self {
            digest: e.finish().finish(),
            items: Some(items.into()),
        }
    }

    /// Whether the list holds no item. Its fingerprint tells, also in a key that the engine read from its state.
    fn is_empty(&self) -> bool {
        self.digest == Self::new(Vec::new()).digest
    }
}

impl<T: Clone> Listed<T> {
    /// The items of `list`, which a command made, for the record of the list. SR9001 names `what` for no list, and for
    /// a list of a key that the engine read from its state. Only the record of such a list holds its items.
    fn made(list: Option<&Self>, what: &str) -> Result<Vec<T>, Failure> {
        let items = list.and_then(|list| list.items.as_deref());
        items.map(<[T]>::to_vec).ok_or_else(|| {
            let message = format!("internal error: the state holds no {what} of a request");
            vec![Diagnostic::error("SR9001", message)]
        })
    }
}

impl<T> PartialEq for Listed<T> {
    fn eq(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

impl<T> Eq for Listed<T> {}

/// The text of a list in the text of a query key (`--explain`, `--trace`): its digest.
impl<T> fmt::Debug for Listed<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.digest, f)
    }
}

impl Request {
    /// The compiler, target libraries and platform conditions share one Rust triple.
    pub(crate) fn triple(&self) -> Result<Option<&str>, Failure> {
        self.target
            .as_deref()
            .map(toolchain::portable::split)
            .transpose()
            .map(|target| target.map(|(triple, _)| triple))
    }

    /// The selected package names. An empty result takes every member. A request with the scope of `project_defaults`
    /// takes `member`, the member that holds its start directory, else the default members of the root.
    pub(crate) fn root_packages(
        &self,
        member: Option<String>,
        defaults: Option<&[String]>,
    ) -> Result<Vec<String>, Failure> {
        if !self.project_defaults || !self.packages.is_empty() {
            return Ok(self.packages.clone());
        }
        match (member, defaults) {
            (Some(member), _) => Ok(vec![member]),
            (None, Some([])) => Err(vec![
                Diagnostic::error("SR4003", "the workspace selects no default package")
                    .help("select a package with `--package` or select all members with `--workspace`"),
            ]),
            (None, defaults) => Ok(defaults.map_or_else(Vec::new, <[String]>::to_vec)),
        }
    }

    /// Feature flags and isolation can change the units of dependencies of the selected packages.
    pub(crate) fn selects_features(&self) -> bool {
        !self.features.is_empty() || self.all_features || !self.default_features || self.isolated
    }

    /// The doc request of this request. Its root crates are the library and the binaries of
    /// each root package. Each member is a root package, so `-p` changes no unit of a dependency. A request that names
    /// features or `--isolated` keeps its root packages, because those flags change the units of their dependencies.
    /// `deps` is false with `--no-deps`, and `private` is `--document-private-items`.
    #[must_use]
    pub fn documented(self, deps: bool, private: bool) -> Self {
        let named = self.selects_features();
        let docs = Docs {
            packages: self.packages.clone(),
            deps,
            private,
        };
        Self {
            packages: if named { self.packages } else { Vec::new() },
            kinds: vec![CrateKind::Lib, CrateKind::Bin],
            docs: Some(docs),
            ..self
        }
    }

    /// The request with no selection: its plan decides each context of each selection of it.
    #[must_use]
    pub(crate) fn whole(&self) -> Self {
        Self {
            selected: None,
            ..self.clone()
        }
    }

    /// The toolchain selection of the request in the project at `root`. An MSRV context selects the
    /// toolchain of its `rust-version` that `subrosa.lock` records, or a local toolchain of that name. A
    /// request with a sanitizer selects the toolchain of the `nightly` role.
    ///
    /// # Errors
    ///
    /// The errors of the selection. For an MSRV context, SR2001 with no such toolchain, and SR2006 for a toolchain of
    /// another release: a newer compiler proves no minimum. The errors of [`nightly`].
    pub(crate) async fn selection(&self, cx: &mut Cx<'_>, root: &Root) -> Result<Selection, Failure> {
        // A bad glibc floor stops the request before a download.
        self.triple()?;
        if self.sanitizer.is_some() {
            return nightly(cx, root).await;
        }
        let selected = (*cx.get::<Selected>(root).await?).clone();
        let Some(bound) = &self.msrv else {
            return Ok(selected);
        };
        let selection = Selection {
            channel: Some(bound.to_string()),
            pin: (*cx.get::<resolve::Minimum>(&(root.clone(), bound.clone())).await?).clone(),
            rustup: None,
            ..selected
        };
        let missing = || {
            Diagnostic::error("SR2001", format!("no toolchain for `rust-version` {bound}"))
                .note("`subrosa.lock` records no toolchain of the release, and no machine key names a local toolchain")
                .help(format!(
                    "set the machine key `dist`, or name a sysroot of rustc {bound} with the machine key \
                     `toolchains.{bound}`"
                ))
        };
        let refuses = |found: &toolchain::Toolchain, name: &str| {
            (found.release != *bound).then(|| {
                let message = format!("the toolchain `{name}` is rustc {}, not rustc {bound}", found.release);
                Diagnostic::error("SR2006", message)
                    .note(format!(
                        "only rustc {bound} proves that users build with `rust-version` {bound}"
                    ))
                    .help(format!(
                        "name a sysroot of rustc {bound} with the machine key `toolchains.{bound}`"
                    ))
            })
        };
        served(cx, selection, (missing, refuses)).await
    }

    /// The selection of the compiler `name` of a plan of the request in the project at `root`, as [`Unit::compiler`]
    /// names it: that of the context, else that of the request.
    ///
    /// # Errors
    ///
    /// The errors of [`Request::selection`], and of the record of the domain.
    pub(crate) async fn compiler(&self, cx: &mut Cx<'_>, root: &Root, name: usize) -> Result<Selection, Failure> {
        match &*cx.get::<NamedCompiler>(&(root.clone(), name)).await? {
            Some(selection) => Ok(selection.clone()),
            None => self.selection(cx, root).await,
        }
    }

    /// The toolchain of the request in the project at `root`, which [`Request::selection`] selects.
    ///
    /// # Errors
    ///
    /// The errors of the selection and of the discovery of the toolchain.
    pub(crate) async fn toolchain(&self, cx: &mut Cx<'_>, root: &Root) -> Result<Value<toolchain::Toolchain>, Failure> {
        let selection = self.selection(cx, root).await?;
        cx.get::<toolchain::Find>(&selection).await
    }
}

/// The selection of the `nightly` role of the project at `root`: the build toolchain when its channel is a nightly. Else
/// the `[toolchain.nightly]` record of `subrosa.lock` for the input `[toolchain] nightly`, or a local toolchain that a
/// machine key names for it.
///
/// # Errors
///
/// SR2001 with no toolchain for the role, SR2007 for a toolchain that is no nightly, and the errors of the record.
async fn nightly(cx: &mut Cx<'_>, root: &Root) -> Result<Selection, Failure> {
    let outline = cx.get::<Load>(root).await?;
    let selected = (*cx.get::<Selected>(root).await?).clone();
    let selection = match crate::project::nightly(outline.settings.toolchain.as_ref()) {
        None => selected,
        Some(input) => Selection {
            channel: Some(input.to_owned()),
            pin: (*cx.get::<resolve::Nightly>(root).await?).clone(),
            rustup: None,
            ..selected
        },
    };
    let channel = selection.channel.clone().unwrap_or_default();
    let missing = || {
        Diagnostic::error("SR2001", "no toolchain for the `nightly` role of `--sanitize`")
            .note("`subrosa.lock` records no nightly, and no machine key names a local toolchain for it")
            .help(format!(
                "set the machine key `dist`, or name the sysroot of a nightly with the machine key \
                 `toolchains.{channel}`"
            ))
    };
    let refuses = |found: &toolchain::Toolchain, name: &str| {
        (!found.nightly()).then(|| {
            let message = format!("the toolchain `{name}` is rustc {}, not a nightly", found.release);
            Diagnostic::error("SR2007", message)
                .note("`--sanitize` takes `-Zsanitizer`, which only a nightly compiler accepts")
                .help("name the sysroot of a nightly with the machine key, or remove the key")
        })
    };
    served(cx, selection, (missing, refuses)).await
}

/// `selection`, the record of a role of the lock or a local toolchain for its channel, once a toolchain serves it:
/// `missing` with neither, and the error that `refuses` gives for the toolchain that it finds, by its name.
///
/// # Errors
///
/// The error of `missing` or of `refuses`, and the errors of the discovery of the toolchain.
async fn served(
    cx: &mut Cx<'_>,
    selection: Selection,
    (missing, refuses): (
        impl FnOnce() -> Diagnostic,
        impl FnOnce(&toolchain::Toolchain, &str) -> Option<Diagnostic>,
    ),
) -> Result<Selection, Failure> {
    if selection.pin.is_none() && !toolchain::has_local(cx, &selection).await? {
        return Err(vec![missing()]);
    }
    let found = cx.get::<toolchain::Find>(&selection).await?;
    let (toolchain::Origin::Local(name) | toolchain::Origin::Installed(name)) = &found.origin;
    match refuses(&found, name) {
        Some(error) => Err(vec![error]),
        None => Ok(selection),
    }
}

impl Default for Request {
    fn default() -> Self {
        Self {
            tool: None,
            packages: Vec::new(),
            project_defaults: false,
            kinds: vec![CrateKind::Lib, CrateKind::Bin],
            each_kind: false,
            crates: Vec::new(),
            target: None,
            profile: "dev".to_owned(),
            features: Listed::new(Vec::new()),
            all_features: false,
            default_features: true,
            isolated: false,
            fixtures: false,
            tests: false,
            once: false,
            selected: None,
            msrv: None,
            sanitizer: None,
            docs: None,
            deps: false,
        }
    }
}

/// Where a unit runs: on the host (build scripts, proc macros, and their inputs) or on the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// The machine that builds.
    Host,
    /// The machine that runs the result.
    Target,
    /// No machine: Clippy reads the source of a crate that a check also builds. No unit needs it, so the compile and
    /// the run of a build script have one key in a check and in a build.
    Lint,
}

impl Role {
    /// The role in a plan for people and in a record.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Target => "target",
            Self::Lint => "lint",
        }
    }
}

/// Why a feature is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The request names it, or it is the `default` of a root package.
    Request,
    /// The feature of the same package enables it.
    Feature(Sym),
    /// The entry `dep` of the package `from` requests it: in its features or `default`, or through `dep/f` in the
    /// feature `by`.
    Entry {
        /// The dependent package.
        from: Sym,
        /// Its entry.
        dep: Sym,
        /// The feature of the dependent that wrote `dep/f`.
        by: Option<Sym>,
    },
    /// The domain context: the entry `dep` of the package `from` requests it, outside this request.
    Domain {
        /// The dependent package.
        from: Sym,
        /// Its entry.
        dep: Sym,
    },
}

impl Cause {
    /// The cause in a diagnostic or human plan.
    pub(crate) fn describe(self, names: &Interner) -> String {
        match self {
            Cause::Request => "the request enables it".to_owned(),
            Cause::Feature(by) => format!("feature `{}` enables it", names.text(by)),
            Cause::Entry { from, dep, by: None } => {
                format!("the entry `{}` of `{}` requests it", names.text(dep), names.text(from))
            }
            Cause::Entry {
                from,
                dep,
                by: Some(by),
            } => format!(
                "feature `{}` of `{}` writes `{}/…`",
                names.text(by),
                names.text(from),
                names.text(dep)
            ),
            Cause::Domain { from, dep } => format!(
                "the entry `{}` of `{}` requests it in the domain",
                names.text(dep),
                names.text(from)
            ),
        }
    }
}

/// The code a compiler invocation must produce for its consumers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lto {
    Object,
    Bitcode,
    Both,
    Link,
}

/// An input of a unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// A library that it links, with the extern name.
    Link {
        /// The name that its code uses.
        name: Sym,
        /// The library unit.
        unit: Id<Unit>,
    },
    /// The run of the build script of its package.
    Run(Id<Unit>),
    /// A binary of its package that an integration test or bench runs. It needs the path of the binary, not its
    /// content.
    Exe(Id<Unit>),
    /// A complete artifact file supplied under a dependency name.
    File {
        /// The dependency name used by its environment variable.
        name: Sym,
        /// The unit that produces the file.
        unit: Id<Unit>,
    },
}

impl Input {
    /// The input unit.
    #[must_use]
    pub const fn unit(&self) -> Id<Unit> {
        match *self {
            Self::Link { unit, .. } | Self::File { unit, .. } | Self::Run(unit) | Self::Exe(unit) => unit,
        }
    }

    fn remap(&mut self, at: &[Option<Id<Unit>>]) {
        let (Self::Link { unit, .. } | Self::File { unit, .. } | Self::Run(unit) | Self::Exe(unit)) = self;
        *unit = at[unit.index()].expect("a selected unit follows all its inputs");
    }
}

/// Where the sources of a package are, which its directory is relative to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    /// A member of the project, in the root.
    Member,
    /// A path package outside the workspace, in the root or outside it.
    Path,
    /// A tree in the store of a version of a registry. Its directory is relative to the store.
    Store {
        /// The name of the registry, which the lock names.
        registry: Sym,
        /// The identity of the registry: `crates-io`, or the URL of its index.
        identity: Sym,
    },
    /// The tree of a git revision in the store. Its directory is relative to the store.
    Git {
        /// The identity of its lock record, `<name> <bucket> (git <url> <kind> <value>)`.
        record: Sym,
        /// Its source in the form of Cargo, `git+<url>?<kind>=<value>#<revision>`, which its unit ID holds.
        cargo: Sym,
    },
}

/// One crate in one context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    /// The unit ID: equal IDs are one unit.
    pub id: B3,
    /// The package name.
    pub package: Sym,
    /// The package directory relative to its place, with `/` on each host. Empty for the root package.
    pub dir: Sym,
    /// Where the package is.
    pub place: Place,
    /// The crate name, or the path of a case of a `ui` crate.
    pub krate: Sym,
    /// What it builds.
    pub kind: CrateKind,
    /// The Rust output types of a library or example.
    pub(crate) crate_types: crate::project::CrateTypes,
    /// The `ui` crate that declares it, for a compile-fail case or a pass case.
    pub set: Option<Sym>,
    /// The root source file, relative to the package directory.
    pub path: Sym,
    /// The edition.
    pub edition: Edition,
    /// Where it runs.
    pub role: Role,
    /// The context that names its compiler or its profile (`Outline::context`), or 0 for those of the request.
    pub compiler: usize,
    /// The triple of its role.
    pub triple: Sym,
    /// Whether rustc builds it as a test harness (`--test`).
    pub harness: bool,
    /// Its codegen settings, in [`Units::codegen`].
    pub codegen: Id<Codegen>,
    /// Derived from the consumers of this plan, also after pruning or reading saved units.
    pub(crate) lto: Lto,
    /// Its enabled features with their causes, by name.
    pub features: Vec<(Sym, Cause)>,
    /// Each custom cfg that its dependents pass, as `--cfg` takes it, in order.
    pub cfg: Vec<Sym>,
    /// What it needs first.
    pub inputs: Vec<Input>,
}

/// The units of a request, each after its inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Units {
    /// The profile of the request, or that of the `[target]` entry of its target.
    pub profile: Sym,
    /// The codegen settings of the units, each once.
    pub codegen: Vec<Codegen>,
    /// The units.
    pub units: Vec<Unit>,
    /// A script input names its consumer, the selected library and a path below that library's package.
    pub(crate) source_files: Vec<(Id<Unit>, Id<Unit>, DependencyFile)>,
    /// Each generator, its executable and the package that owns the files. A virtual workspace has no package.
    pub(crate) generators: Vec<(Id<Unit>, Option<Sym>, Generator)>,
    /// The units that the request names.
    pub roots: Vec<Id<Unit>>,
    /// The doctests of each root library: the library, and the inputs of its test harness, which they link
    /// beside it, also when `test = false` keeps the harness out.
    pub doctests: Vec<(Id<Unit>, Vec<Input>)>,
    /// Each crate of a root package that the plan leaves out because its package does not enable each feature that its
    /// `requires` names: its package, its name and its kind, and each such feature, in the order of `requires`. A case
    /// of a `ui` crate gives the name of that crate and the kind `ui`, once for each case.
    pub waiting: Vec<(Sym, (Sym, CrateKind), Vec<Sym>)>,
    /// Each case of a `ui` crate of a root package that its `ignore` keeps out: its package, its `ui` crate, and the text
    /// of the `ignore`, once for each case.
    pub ignored: Vec<(Sym, Sym, Sym)>,
    /// Each test of a root package that a `ui` crate replaces. A run of its crate starts no process for the test, and
    /// its outcome is `filtered`. A word that takes the test takes each case of the `ui` crate.
    pub replaced: Vec<ReplacedTest>,
}

/// A test that a `ui` crate replaces: its package and that `ui` crate, the name and the
/// kind of the one crate whose root file holds it, and its name as libtest lists it.
pub type ReplacedTest = ((Sym, Sym), (Sym, CrateKind), String);

impl Unit {
    /// Whether the test runner can execute the linked file of this unit.
    pub(crate) const fn test_binary(&self) -> bool {
        self.harness
            || matches!(
                self.kind,
                CrateKind::Test | CrateKind::Bench | CrateKind::Ui | CrateKind::Fuzz
            )
    }

    /// Whether its package is a member.
    #[must_use]
    pub fn member(&self) -> bool {
        self.place == Place::Member
    }

    /// Each binary, by its unit, whose final file this unit runs (`CARGO_BIN_EXE_<name>`).
    pub(crate) fn exes(&self) -> impl Iterator<Item = Id<Unit>> + '_ {
        (self.inputs.iter()).filter_map(|input| match *input {
            Input::Exe(bin) => Some(bin),
            _ => None,
        })
    }

    /// Each unit whose artifact file this unit takes (`CARGO_BIN_FILE_<DEP>`).
    pub(crate) fn files(&self) -> impl Iterator<Item = Id<Unit>> + '_ {
        (self.inputs.iter()).filter_map(|input| match *input {
            Input::File { unit, .. } => Some(unit),
            _ => None,
        })
    }

    /// The path and the edition of the crate root of this member in the project at `root`. Lowering checks
    /// `project::CanRecordUnused` there. `None` for a unit that is no member.
    pub(crate) fn member_root(&self, root: &Path, names: &Interner) -> Option<(PathBuf, Edition)> {
        self.member().then(|| {
            (
                root.join(names.text(self.dir)).join(names.text(self.path)),
                self.edition,
            )
        })
    }
}

impl Units {
    /// The selected generators occupy the first run actions, in declaration order.
    pub(crate) fn generator(&self, index: usize) -> Option<&Generator> {
        self.generators
            .get(index.checked_sub(self.units.len())?)
            .map(|(_, _, task)| task)
    }

    /// Each consumer precedes its libraries in this walk. A doctest links with ordinary object code.
    /// Returns `None` for a missing profile or a reference outside the preceding units.
    pub(super) fn with_lto(mut self) -> Option<Self> {
        let links = |settings: &Codegen| matches!(settings.lto, "thin" | "fat");
        if !self.codegen.iter().any(links) {
            return Some(self);
        }
        let mut needs = vec![(false, false); self.units.len()];
        for &(lib, ref inputs) in &self.doctests {
            needs.get_mut(lib.index())?.0 = true;
            for input in inputs {
                if let Input::Link { unit, .. } = input {
                    needs.get_mut(unit.index())?.0 = true;
                }
            }
        }
        for root in &self.roots {
            let unit = self.units.get(root.index())?;
            if unit.role == Role::Target && links(self.codegen.get(unit.codegen.index())?) {
                needs[root.index()].1 = true;
            }
        }
        for (index, unit) in self.units.iter_mut().enumerate().rev() {
            let enabled = unit.role == Role::Target && links(self.codegen.get(unit.codegen.index())?);
            let (object, bitcode) = needs[index];
            let types = || unit.crate_types.of(unit.kind);
            let can_link = unit.harness || types().all(|kind| matches!(kind, "bin" | "cdylib" | "staticlib"));
            unit.lto = if enabled && can_link {
                Lto::Link
            } else if unit.role == Role::Host || unit.harness || !unit.crate_types.rust_archive(unit.kind) {
                Lto::Object
            } else {
                let native = types().any(|kind| !matches!(kind, "lib" | "rlib"));
                match (object || native || !enabled, bitcode || enabled && !object) {
                    (true, true) => Lto::Both,
                    (true, false) => Lto::Object,
                    (false, _) => Lto::Bitcode,
                }
            };
            for input in &unit.inputs {
                if let Input::Link { unit: library, .. } = input
                    && unit.role != Role::Lint
                {
                    let need = needs[..index].get_mut(library.index())?;
                    need.0 |= matches!(unit.lto, Lto::Both | Lto::Object);
                    need.1 |= unit.lto != Lto::Object;
                }
            }
        }
        Some(self)
    }

    /// The third-party units that the first-party units of these units need, with their inputs, as `sr build --deps`
    /// builds them: each unit of a tree of the store whose inputs are such units. No unit is a root, so no package is
    /// primary and no file is final. Each unit keeps its context and its code for link-time optimization. So the later
    /// build of the same request finds each of them in the store.
    #[must_use]
    pub(crate) fn third_party(&self) -> Self {
        let mut at: Vec<Option<Id<Unit>>> = vec![None; self.units.len()];
        let mut units = Vec::new();
        for (index, unit) in self.units.iter().enumerate() {
            // A third-party unit that needs a first-party unit waits for the source of the later build.
            if !matches!(unit.place, Place::Store { .. } | Place::Git { .. })
                || unit.inputs.iter().any(|input| at[input.unit().index()].is_none())
            {
                continue;
            }
            let mut unit = unit.clone();
            for input in &mut unit.inputs {
                input.remap(&at);
            }
            at[index] = Some(id(units.len()));
            units.push(unit);
        }
        Self {
            codegen: self.codegen.clone(),
            units,
            source_files: self.moved_files(&at),
            ..Self::none(self.profile)
        }
    }

    /// Keep a file binding with its two units when a selection changes their indices.
    fn moved_files(&self, at: &[Option<Id<Unit>>]) -> Vec<(Id<Unit>, Id<Unit>, DependencyFile)> {
        self.source_files
            .iter()
            .filter_map(|(owner, source, file)| Some((at[owner.index()]?, at[source.index()]?, file.clone())))
            .collect()
    }

    /// The units of a plan with no unit, in the profile `profile`: those of the run of a bundle, which builds nothing.
    #[must_use]
    pub fn none(profile: Sym) -> Self {
        Self {
            profile,
            codegen: Vec::new(),
            units: Vec::new(),
            source_files: Vec::new(),
            roots: Vec::new(),
            generators: Vec::new(),
            doctests: Vec::new(),
            waiting: Vec::new(),
            ignored: Vec::new(),
            replaced: Vec::new(),
        }
    }

    /// Only the build script receives dependency files. A task can share its consumer.
    pub(crate) fn files_of(
        &self,
        (program, owner): (Id<Unit>, Id<Unit>),
    ) -> impl Iterator<Item = (Id<Unit>, &DependencyFile)> {
        let script = self.units[program.index()].kind == CrateKind::Build;
        self.source_files
            .iter()
            .filter_map(move |(consumer, source, file)| (script && *consumer == owner).then_some((*source, file)))
    }

    /// The set of the libraries in the input closure of `unit`.
    pub(crate) fn libraries(&self, unit: usize) -> BitSet<Unit> {
        self.closure(&self.units[unit].inputs)
    }

    /// The set of the libraries in the closure of `inputs`.
    /// A proc macro holds its own dependencies, so the walk stops at its dylib.
    pub(crate) fn closure(&self, inputs: &[Input]) -> BitSet<Unit> {
        let mut seen = BitSet::new(self.units.len());
        let mut stack = vec![inputs];
        while let Some(inputs) = stack.pop() {
            for input in inputs {
                if let Input::Link { unit: library, .. } = *input
                    && seen.insert(library)
                    && self.units[library.index()].kind != CrateKind::ProcMacro
                {
                    stack.push(&self.units[library.index()].inputs);
                }
            }
        }
        seen
    }

    /// Whether `one` and `other` compile the same member crate for the same target, with equal features and cfg. A flag
    /// such as `-Zsanitizer`, `panic` and the two kinds of checks set a cfg too.
    pub(crate) fn same_crate(&self, one: &Unit, other: &Unit) -> bool {
        let crate_of = |unit: &Unit| (unit.dir, unit.krate, unit.kind, unit.harness, unit.triple);
        let features = |unit: &Unit| unit.features.iter().map(|feature| feature.0).collect::<Vec<_>>();
        let settings = |unit: &Unit| {
            let codegen = &self.codegen[unit.codegen.index()];
            (
                &codegen.rustflags,
                codegen.panic,
                codegen.debug_assertions,
                codegen.overflow_checks,
            )
        };
        one.member()
            && other.member()
            && crate_of(one) == crate_of(other)
            && one.cfg == other.cfg
            && features(one) == features(other)
            && settings(one) == settings(other)
    }

    /// Whether a check builds each unit too: each unit of the host, each artifact file, and the libraries that they link.
    pub(crate) fn built(&self) -> Vec<bool> {
        let mut built: Vec<bool> = self.units.iter().map(|unit| unit.role == Role::Host).collect();
        for file in self.units.iter().flat_map(Unit::files) {
            built[file.index()] = true;
        }
        for (index, unit) in self.units.iter().enumerate().rev() {
            if built[index] {
                for input in &unit.inputs {
                    if let Input::Link { unit, .. } = *input {
                        built[unit.index()] = true;
                    }
                }
            }
        }
        built
    }

    pub(crate) fn root_set(&self) -> BitSet<Unit> {
        let mut set = BitSet::new(self.units.len());
        for &root in &self.roots {
            set.insert(root);
        }
        set
    }

    /// The shortest package path from a requested unit to `unit`, through unit inputs. For example,
    /// `app → bar → foo` locates a dependency package in the build.
    pub(crate) fn path(&self, names: &crate::model::Interner, unit: usize) -> String {
        let mut came: Vec<Option<usize>> = vec![None; self.units.len()];
        let mut seen = self.root_set();
        let mut next: std::collections::VecDeque<usize> = self.roots.iter().map(|root| root.index()).collect();
        while let Some(at) = next.pop_front() {
            if at == unit {
                break;
            }
            for input in &self.units[at].inputs {
                if seen.insert(input.unit()) {
                    came[input.unit().index()] = Some(at);
                    next.push_back(input.unit().index());
                }
            }
        }
        let mut packages = vec![self.units[unit].package];
        let mut at = unit;
        while let Some(before) = came[at] {
            if packages.last() != Some(&self.units[before].package) {
                packages.push(self.units[before].package);
            }
            at = before;
        }
        let packages: Vec<&str> = packages.iter().rev().map(|&package| names.text(package)).collect();
        packages.join(" → ")
    }

    /// The dependents of each unit: its inputs, reversed.
    #[must_use]
    pub fn dependents(&self) -> Csr<Unit> {
        let edges = (self.units.iter().enumerate())
            .flat_map(|(index, unit)| unit.inputs.iter().map(move |input| (input.unit(), id(index))));
        Csr::from_edges(self.units.len(), edges)
    }

    /// Each root and every unit it needs. The plan places each input before its consumer.
    pub(crate) fn needed(&self, roots: impl IntoIterator<Item = Id<Unit>>) -> BitSet<Unit> {
        let mut needed = BitSet::new(self.units.len());
        for root in roots {
            needed.insert(root);
        }
        self.include_inputs(&mut needed);
        needed
    }

    fn include_inputs(&self, needed: &mut BitSet<Unit>) {
        for (at, unit) in self.units.iter().enumerate().rev() {
            if needed.contains(id(at)) {
                for input in &unit.inputs {
                    needed.insert(input.unit());
                }
            }
        }
    }

    /// The units that the roots whose IDs `kept` holds need: each such root and its input closure, in plan order, with
    /// equal contexts. Keep fixture roots for every test selection.
    #[must_use]
    fn pruned(&self, kept: &[B3], fixtures: bool) -> Self {
        let kept: FastSet<B3> = kept.iter().copied().collect();
        let mut needed = BitSet::new(self.units.len());
        let roots: Vec<_> = self
            .roots
            .iter()
            .copied()
            .filter(|root| {
                let u = &self.units[root.index()];
                let keep = kept.contains(&u.id) || fixtures && u.kind == CrateKind::Bin && !u.harness;
                if keep {
                    needed.insert(*root);
                }
                keep
            })
            .collect();
        // Select doctests before adding their inputs. Only a retained root supplies its doctests.
        let doctests: Vec<_> = self.doctests.iter().filter(|(lib, _)| needed.contains(*lib)).collect();
        for (_, inputs) in &doctests {
            for input in inputs {
                needed.insert(input.unit());
            }
        }
        self.include_inputs(&mut needed);
        let mut at = vec![None; self.units.len()];
        let mut units = Vec::with_capacity(needed.len());
        for index in &needed {
            let mut unit = self.units[index.index()].clone();
            for input in &mut unit.inputs {
                input.remap(&at);
            }
            at[index.index()] = Some(id(units.len()));
            units.push(unit);
        }
        let moved = |unit: Id<Unit>| at[unit.index()].expect("a selected root is needed");
        let doctests = (doctests.into_iter())
            .map(|(lib, inputs)| {
                let mut inputs = inputs.clone();
                for input in &mut inputs {
                    input.remap(&at);
                }
                (moved(*lib), inputs)
            })
            .collect();
        Self {
            profile: self.profile,
            codegen: self.codegen.clone(),
            units,
            source_files: self.moved_files(&at),
            roots: roots.into_iter().map(moved).collect(),
            generators: self
                .generators
                .iter()
                .filter_map(|(unit, owner, task)| Some((at[unit.index()]?, *owner, task.clone())))
                .collect(),
            doctests,
            waiting: self.waiting.clone(),
            ignored: self.ignored.clone(),
            replaced: self.replaced.clone(),
        }
        .with_lto()
        .expect("the pruned units retain their profiles and inputs")
    }
}

/// The IDs of the root units that the selection of a request keeps, in the order of the selection. The
/// key of the command that made the selection gives them. The state keeps them for each later reader, because a key
/// that the engine reads from its state holds only their digest.
#[derive(Debug)]
pub(crate) struct KeptIds;

impl Query for KeptIds {
    const NAME: &'static str = "KeptIds";
    type Key = (Root, Request);
    type Value = Vec<B3>;

    async fn compute(_: &mut Cx<'_>, (_, request): &(Root, Request)) -> Result<Vec<B3>, Failure> {
        Listed::made(request.selected.as_ref(), "IDs of the selection")
    }
}

/// The names of the features that a request names ([`Request::features`]), in its order. The key of the command that
/// made the request gives them. The state keeps them for each later reader, as [`KeptIds`] keeps the IDs of a
/// selection.
#[derive(Debug)]
pub(crate) struct FeatureNames;

impl Query for FeatureNames {
    const NAME: &'static str = "FeatureNames";
    type Key = (Root, Request);
    type Value = Vec<String>;

    async fn compute(_: &mut Cx<'_>, (_, request): &(Root, Request)) -> Result<Vec<String>, Failure> {
        Listed::made(Some(&request.features), "names of the features")
    }
}

/// The build that an operation starts while its plan waits for the compiler of a context ([`beside`]): its key, a
/// request of third-party units ([`Request::deps`]), and its report. `None` while that build runs.
#[derive(Debug)]
pub(crate) struct Ahead(pub(crate) Option<(<Built as Query>::Key, Report)>);

/// Marks the engine of the build of [`Ahead`], whose plan leaves out each crate of a compiler that the store lacks.
#[derive(Debug)]
struct Partial;

/// The platform of `selection`, the compiler of a context. While the store lacks that compiler, the build of [`Ahead`]
/// runs beside its install, in an engine and a store operation of its own. The end of the install ends the build. The
/// whole plan then takes each result from the store.
async fn beside(cx: &mut Cx<'_>, selection: &Selection) -> Result<toolchain::Platform, Failure> {
    let waits = cx.lent::<Ahead>().is_some_and(|ahead| ahead.0.is_some()) && toolchain::absent(cx, selection).await?;
    let ahead = (cx.lent::<Ahead>().filter(|_| waits)).and_then(|ahead| ahead.0.take());
    let Some((key, report)) = ahead else {
        return toolchain::platform(cx, selection.clone(), (None, None)).await;
    };
    let (runtime, mut engine) = (cx.runtime(), cx.apart());
    if let Some(settings) = cx.lent::<Settings>() {
        engine.lend(settings.clone());
    }
    if let Some(origins) = cx.lent::<Origins>() {
        engine.lend(origins.clone());
    }
    if let Some(home) = cx.lent::<CargoHome>() {
        engine.lend(home.clone());
    }
    // A lock that this build repairs stays in memory.
    engine.lend(resolve::UpdateEdits::default());
    engine.lend(Partial);
    engine.lend(report);
    let build = rt::boxed(|| async {
        // The build of the whole plan compiles a unit that fails here again, and reports it.
        drop(engine.get::<Built>(runtime, &key).await);
        std::future::pending::<Infallible>().await
    });
    let install = toolchain::platform(cx, selection.clone(), (None, None));
    let Err(platform) = rt::until(install, build).await;
    if let Some(ahead) = cx.lent::<Ahead>() {
        ahead.0 = Some((key, engine.reclaim().unwrap_or_default()));
    }
    platform
}

/// The unit graph of a request.
#[derive(Debug)]
pub(crate) struct Plan;

impl Plan {
    /// The key of the plan of `request` at `root` in `mode`: the request with no docs. So `sr doc` and `sr check` of one
    /// request share one plan. Only a check has the units of [`Role::Lint`]. Each reader of a plan takes its key here.
    pub(crate) fn key(root: &Root, request: &Request, mode: Mode) -> (Root, Request, Mode) {
        let request = Request {
            docs: None,
            ..request.clone()
        };
        (root.clone(), request, mode)
    }
}

impl Query for Plan {
    const NAME: &'static str = "Plan";
    type Key = (Root, Request, Mode);
    type Value = Units;

    async fn compute(cx: &mut Cx<'_>, (root, request, mode): &Self::Key) -> Result<Units, Failure> {
        let listed = (root.clone(), request.clone());
        if request.selected.is_some() {
            let kept = cx.get::<KeptIds>(&listed).await?;
            let whole = cx.get::<Self>(&(root.clone(), request.whole(), *mode)).await?;
            return Ok(whole.pruned(&kept, request.tests && !request.crates.is_empty()));
        }
        // A request that names no feature needs no record of the names.
        let features = match request.features.is_empty() {
            true => None,
            false => Some(cx.get::<FeatureNames>(&listed).await?),
        };
        let named = features.as_ref().map_or(&[][..], |names| names.as_slice());
        // Resolve the fixture binaries as one build of their own. Start the test graph with its units.
        // The usual unit identity check shares only compiles with the same settings and linked inputs.
        let mut tests;
        let (request, initial) = if request.tests && !request.crates.is_empty() {
            tests = request.clone();
            let crates = std::mem::take(&mut tests.crates);
            let mut packages: Vec<_> = crates
                .iter()
                .filter_map(|name| name.split_once('/').map(|(pkg, _)| pkg.to_owned()))
                .collect();
            packages.dedup();
            let bins = Request {
                packages,
                crates,
                kinds: vec![CrateKind::Bin],
                profile: request.profile.clone(),
                target: request.target.clone(),
                sanitizer: request.sanitizer,
                once: request.once,
                fixtures: true,
                ..Request::default()
            };
            (&tests, Some(cx.get::<Self>(&(root.clone(), bins, Mode::Build)).await?))
        } else {
            (request, None)
        };
        let outline = cx.get::<Load>(root).await?;
        let root_packages = request.root_packages(None, outline.settings.default_members.as_deref())?;
        let mut profiles = Cow::Borrowed(&outline.settings.profiles[..]);
        let (base, coverage, _) =
            profile::chain(&profiles, &request.profile).ok_or_else(|| profile::unknown(&request.profile))?;
        // A profile that instruments its first-party class runs no doctest, as `cargo llvm-cov` runs none.
        // rustdoc keeps no doctest binary, so no merge reads its counters.
        let runs_doctests = request.tests && !coverage;
        // During toolchain installation beside planning, an initial walk without toolchain facts downloads
        // unconditional edge trees. A walk with the facts follows it.
        // An MSRV context takes no first walk: the install beside the plan is that of the build toolchain.
        let installing = request.msrv.is_none()
            && cx
                .lent::<toolchain::Installing>()
                .is_some_and(|installing| installing.0.is_some());
        let selection = request.selection(cx, root).await?;
        let (target, msrv) = (request.triple()?, request.msrv.as_ref());
        let mut walk = match installing {
            true => Walk::first(cx, root, (&selection, None), request.tool.is_none()).await?,
            false => {
                Walk::new(
                    cx,
                    root,
                    (&selection, (target, request.sanitizer), msrv),
                    request.tool.is_none(),
                )
                .await?
            }
        };
        // A plan holds a current solution: the lock of each domain of its root packages, which replays with no index
        // read.
        let mut domains: Vec<usize> = match root_packages.is_empty() {
            _ if request.tool.is_some() => Vec::new(),
            true => (0..outline.domains.len()).collect(),
            false => (root_packages.iter())
                .filter_map(|name| walk.members.get(&cx.names().read().get(name.as_bytes())?))
                .filter_map(|&package| walk.pkgs[package].domain)
                .collect(),
        };
        domains.sort_unstable();
        domains.dedup();
        let complete = domains.len() == outline.domains.len() && resolve::needs_each_lock(&outline);
        let mut locks = Vec::new();
        for &domain in &domains {
            let key = (root.clone(), domain);
            if cx.lent::<resolve::PlanLocks>().is_some() {
                // A deleted lock can resolve to the same graph. Its plan must still publish the replacement.
                cx.check::<crate::engine::inputs::Written>(&root.native().join(&walk.files[domain]))
                    .await?;
            }
            if complete {
                locks.push(cx.get::<resolve::Replayed>(&key).await?);
            } else {
                cx.check::<resolve::Replayed>(&key).await?;
            }
        }
        if complete {
            resolve::unmatched(&outline.settings, locks.iter().map(|lock| &**lock))?;
        }
        // The walk checks each edge that it reads. Without `--locked`, a broken lock
        // resolves again through `Locked`, and the plan walks again. A lock that comes back with the same records means
        // that a manifest in the store and the index of its registry disagree.
        let locked = cx
            .lent::<resolve::Report>()
            .is_some_and(|report| report.locked.is_some());
        let mut resolved = false;
        // The same target, roles and feature request apply to every walk. A different plan starts empty.
        let mut cycles = FastMap::<usize, Vec<resolve::Cycle>>::default();
        // Walks do not wait for individual downloads. Missing trees download concurrently, and dependent nodes
        // settle on arrival.
        let mut trees = Trees::new(cx, root).await;
        loop {
            walk.fixtures = request.fixtures;
            walk.profiled(cx, &profiles, &request.profile)?;
            if request.fixtures || !request.isolated && outline.settings.domain_features() {
                walk.floor = Some(FastMap::default());
            }
            let roots = match &request.tool {
                Some(selector) => {
                    let (roots, own) = walk.tool(cx, selector, request.crates.first(), trees.as_mut()).await?;
                    walk.profiled(cx, &own, &request.profile)?;
                    profiles = Cow::Owned(own);
                    roots
                }
                None => {
                    walk.request(cx, (request, &root_packages), (named, runs_doctests, base == "fuzz"))
                        .await?
                }
            };
            walk.fetch(cx, trees.as_mut()).await?;
            // Toolchain installation supplies facts that the initial walk did not have.
            if walk.facts.is_empty() {
                walk = Walk::new(
                    cx,
                    root,
                    (&selection, (target, request.sanitizer), msrv),
                    request.tool.is_none(),
                )
                .await?;
                continue;
            }
            if request.tool.is_none() && !request.fixtures {
                let products = *mode == Mode::Build && !request.tests;
                walk.generators(cx, &outline, (products, request.packages.is_empty()), trees.as_mut())
                    .await?;
            }
            let errors = match walk.finish() {
                Ok(()) => {
                    // One run of `llvm-profdata` and `llvm-cov` reads the counters of one LLVM.
                    let of = |&(node, _): &(usize, _)| walk.facts[walk.nodes[node].target.facts].0;
                    let covered = (roots.0.iter().map(of))
                        .filter(|name| walk.compilers[name].profile.is_none())
                        .min();
                    let requested = &walk.facts[walk.requested.facts].1.target;
                    let tables = (&outline.settings.targets[..], &profiles[..]);
                    let mut targets = Vec::with_capacity(walk.facts.len());
                    for (at, (name, facts)) in walk.facts.iter().enumerate() {
                        let compiler = &walk.compilers[name];
                        let profile = compiler.profile.as_deref().unwrap_or(&request.profile);
                        let unique_dwo = toolchain::unique_dwo(&compiler.release, compiler.date.as_deref());
                        let mut profile = profile::on(cx, tables, profile, (facts, unique_dwo))?;
                        if Some(*name) != covered {
                            profile.classes.iter_mut().for_each(|class| class.coverage = false);
                        }
                        let requested = at != compiler.host && facts.target == *requested;
                        if let Some(target) = request.target.as_deref().filter(|_| requested) {
                            let toolchain = cx.get::<toolchain::Find>(&compiler.selection).await?;
                            toolchain::portable::configure(cx, &toolchain, target, &mut profile.classes).await?;
                        }
                        targets.push(profile);
                    }
                    let own = &walk.compiler_of(walk.context(walk.requested)).profile;
                    let profile = own.as_deref().unwrap_or(&request.profile);
                    let mut cycle = Vec::new();
                    let units = match walk.units(cx, profile, &targets, &roots, initial.as_deref(), &mut cycle) {
                        Ok(units) => units,
                        Err(errors) => {
                            if locked
                                || request.tool.is_some()
                                || msrv.is_some()
                                || walk.partial
                                || cx.lent::<resolve::PlanLocks>().is_none()
                            {
                                return Err(errors);
                            }
                            let Some((domain, conflict)) = walk.cycle(cx, &cycle).await? else {
                                return Err(errors);
                            };
                            let failed = cycles.entry(domain).or_default();
                            // Every iteration excludes another selection in the finite input graph.
                            if failed.contains(&conflict) {
                                return Err(errors);
                            }
                            failed.push(conflict);
                            let key = (root, domain, walk.files[domain].as_str());
                            resolve::reconsider(cx, key, &Arc::from(failed.as_slice()), &errors).await?;
                            if complete {
                                locks[domain] = cx.get::<resolve::Replayed>(&(root.clone(), domain)).await?;
                                resolve::unmatched(&outline.settings, locks.iter().map(|lock| &**lock))?;
                            }
                            walk = Walk::new(cx, root, (&selection, (target, request.sanitizer), msrv), true).await?;
                            continue;
                        }
                    };
                    if !request.fixtures {
                        resolve::PlanLocks::publish(cx, root, &walk.files).await?;
                    }
                    return Ok(match mode {
                        _ if request.deps => units.third_party(),
                        Mode::Check => walk.lints(units, outline.settings.clippy),
                        Mode::Build => units,
                    });
                }
                Err(errors) => errors,
            };
            let broken = errors.iter().any(|error| error.code == "SR6016");
            if locked || !broken {
                return Err(errors);
            }
            // The lock resolves again once. A lock that breaks again holds what a manifest contradicts.
            let mut moved = false;
            if !resolved {
                for &domain in &domains {
                    let key = (root.clone(), domain);
                    let read = cx.get::<resolve::Replayed>(&key).await?;
                    let since = cx.mark();
                    let repaired = cx.get::<resolve::Locked>(&key).await?;
                    if repaired != read {
                        moved = true;
                        // A preview leaves the old lock on disk. Share the repair with every domain walk.
                        if cx.lent::<resolve::UpdateEdits>().is_some() || cx.lent::<resolve::PlanLocks>().is_some() {
                            cx.replace::<resolve::Replayed>(&key, (*repaired).clone(), since)
                                .await?;
                        }
                    }
                }
                resolved = true;
            }
            if !moved {
                return Err(errors.into_iter().map(disagree).collect());
            }
            walk = Walk::new(
                cx,
                root,
                (&selection, (target, request.sanitizer), msrv),
                request.tool.is_none(),
            )
            .await?;
        }
    }
}

/// SR4007 replaces SR6016 when a lock resolves again with the same records. The stored package manifest and its
/// version's index record disagree.
fn disagree(error: Diagnostic) -> Diagnostic {
    if error.code != "SR6016" {
        return error;
    }
    let message = "a manifest in the store disagrees with the index record of its version";
    let disagrees = (error.notes.iter()).fold(Diagnostic::error("SR4007", message), |disagrees, note| {
        disagrees.note(note.clone())
    });
    disagrees.note("the lock resolved again against the index, and it holds the same records")
}

/// The domain set of each third-party package that the members of one domain reach in one scope, on one triple.
/// The key holds the domain and the scope: whether it is dev, and whether it is that of a test run of the default
/// members, which fixtures take.
#[derive(Debug)]
pub(crate) struct DomainFeatures;

impl DomainFeatures {
    /// The walk that determines the features of third-party packages in this scope.
    async fn walk(
        cx: &mut Cx<'_>,
        root: &Root,
        (domain, dev, defaults): (usize, bool, bool),
        triple: &str,
    ) -> Result<Walk, Failure> {
        // No edge leaves the scope of its node, so the sets of a scope come from its roots alone. A build reads no
        // tree of a test, an example, or a bench. The walk downloads each tree that the store lacks.
        let selection = cx.get::<Selected>(root).await?;
        let mut walk = Walk::new(cx, root, (&selection, (Some(triple), None), None), true).await?;
        let mut trees = Trees::new(cx, root).await;
        if defaults {
            // A test run seeds its packages from the set of each member.
            let outline = cx.get::<Load>(root).await?;
            walk.floor = outline.settings.domain_features().then(FastMap::default);
            let defaults = outline.settings.default_members.as_deref();
            walk.domain(cx, (domain, dev), defaults).await?;
        } else {
            walk.domain(cx, (domain, dev), None).await?;
        }
        walk.fetch(cx, trees.as_mut()).await?;
        walk.finish()?;
        Ok(walk)
    }
}

impl Query for DomainFeatures {
    const NAME: &'static str = "DomainFeatures";
    type Key = (Root, (usize, bool, bool), String);
    type Value = DomainSets;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, (domain, dev, defaults), triple): &(Root, (usize, bool, bool), String),
    ) -> Result<DomainSets, Failure> {
        let walk = Self::walk(cx, root, (*domain, *dev, *defaults), triple).await?;
        // A program that the domain takes as a file brings nodes of its own domain and scope into the walk.
        let mut sets: Vec<DomainSet> = (walk.nodes.iter())
            .filter(|node| (node.domain, node.dev) == (*domain, *dev) && walk.pkgs[node.package].domain.is_none())
            .map(|node| {
                Ok(DomainSet {
                    dir: walk.pkgs[node.package].dir,
                    place: walk.pkgs[node.package].place,
                    role: node.target.role,
                    triple: cx.intern(&walk.facts[node.target.facts].1.target)?,
                    given: walk.given[node.target.given].clone(),
                    features: node.features.clone(),
                    cfg: node.cfg.clone(),
                })
            })
            .collect::<Result<_, Failure>>()?;
        let names = cx.names().read();
        sets.sort_by(|a, b| {
            (names.text(a.dir), a.role as u8, names.text(a.triple)).cmp(&(
                names.text(b.dir),
                b.role as u8,
                names.text(b.triple),
            ))
        });
        Ok(DomainSets { sets })
    }
}

/// The value of [`DomainFeatures`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DomainSets {
    pub(super) sets: Vec<DomainSet>,
}

/// The features and cfg of one third-party package and role in the domain context of one scope, for one list of cfgs of
/// its program ([`Walk::given`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DomainSet {
    pub(super) dir: Sym,
    pub(super) place: Place,
    pub(super) role: Role,
    pub(super) triple: Sym,
    pub(super) given: Vec<Sym>,
    pub(super) features: Vec<(Sym, Cause)>,
    pub(super) cfg: Vec<Sym>,
}

/// The domain sets of one scope, with the place of each set by its package directory, its place, its role, its triple,
/// and the cfgs of its program. So a seed finds the set of a node with no search of the sets.
struct Floor {
    sets: Value<DomainSets>,
    at: FastMap<(Sym, Place, Role, Sym, Vec<Sym>), usize>,
}

/// One package that a walk reaches.
struct Pkg {
    package: Value<Package>,
    /// Whether the request selects this member. Its test dependencies contribute features in the dev scope.
    selected: bool,
    /// Its directory relative to its place, with `/`.
    dir: Sym,
    place: Place,
    /// The domain of a member. `None` for a third-party package.
    domain: Option<usize>,
    /// The library, which `Lib` takes (see [`library`]).
    library: Option<usize>,
    /// The library that the other crates of the package and its dependents link: a lib or proc-macro library.
    lib: Option<usize>,
    build: Option<usize>,
    /// What each declared feature enables.
    features: Vec<(Sym, Vec<Entry<Sym>>)>,
}

impl Pkg {
    fn new(cx: &Cx<'_>, package: Value<Package>, place: Place, domain: Option<usize>) -> Result<Self, Failure> {
        let library = library(&package);
        let lib = library.filter(|&lib| package.crates[lib].kind.rust_library());
        let build = package.crates.iter().position(|krate| krate.kind == CrateKind::Build);
        let dir = slashed(&package.dir);
        let features = (package.features.iter())
            .map(|feature| {
                let mut enables = Vec::with_capacity(feature.enables.len());
                for &item in &feature.enables {
                    let entry = Entry::read(cx.names(), item)?;
                    if let Entry::Dep(forward) = entry
                        && let Entry::Weak(dep, wanted) = Entry::read(cx.names(), forward)?
                    {
                        enables.push(Entry::Dep(dep));
                        enables.push(Entry::Weak(dep, wanted));
                        if dep != feature.name && package.features.iter().any(|f| f.name == dep) {
                            enables.push(Entry::Implied(dep));
                        }
                    } else {
                        enables.push(entry);
                    }
                }
                Ok((feature.name, enables))
            })
            .collect::<io::Result<_>>()
            .map_err(resource)?;
        Ok(Self {
            dir: cx.intern(&dir)?,
            selected: false,
            place,
            domain,
            library,
            lib,
            build,
            features,
            package,
        })
    }

    /// The root crates of the kinds that `wanted` takes. `Lib` takes the library one time, or in each of its kinds when
    /// `each_kind` holds. Other kinds take matching crates. `Test` takes the test harness of the library and of each
    /// binary, each compile-fail case, and each bench and example with `test = true`. Each is an index, and whether
    /// rustc builds it as a test harness.
    fn roots(&self, wanted: impl Fn(CrateKind) -> bool, each_kind: bool) -> Vec<(usize, bool)> {
        let mut roots = Vec::new();
        let name = self.library.map(|library| self.package.crates[library].name);
        for (index, krate) in self.package.crates.iter().enumerate() {
            // `test = false` keeps the unit tests of a crate out. `test = true` builds a bench or an example with its
            // harness in place of its own build, as `cargo test` builds it.
            let tested = wanted(CrateKind::Test) && krate.test;
            let library = Some(index) == self.library;
            let taken = wanted(CrateKind::Lib)
                && (library || (each_kind && krate.kind.is_library() && name == Some(krate.name)));
            let own = match krate.kind {
                CrateKind::Lib | CrateKind::ProcMacro => taken,
                CrateKind::Build => false,
                CrateKind::Test | CrateKind::Ui => tested,
                CrateKind::Bench | CrateKind::Example if tested => false,
                kind => wanted(kind) || taken,
            };
            if own {
                roots.push((index, krate.kind.dev() && krate.harness));
            }
            match krate.kind {
                CrateKind::Bin | CrateKind::Example if tested => roots.push((index, true)),
                CrateKind::Bench if tested => roots.push((index, krate.harness)),
                _ if tested && library => roots.push((index, true)),
                _ => {}
            }
        }
        roots
    }

    /// The library that a crate links: the lib or proc-macro crate of this package, or of one named crate group.
    fn linked(&self, own: Option<usize>) -> Option<usize> {
        match own {
            None => self.lib,
            Some(own) => self
                .package
                .crates
                .iter()
                .position(|krate| krate.name == self.package.crates[own].name && krate.kind.rust_library()),
        }
    }

    /// Its identity in a lock: its name and bucket, and its source when it is not a member.
    fn identity(&self, names: &Interner) -> String {
        let version = self.package.version.as_deref().cloned();
        let bucket = version.unwrap_or(Version::new(0, 0, 0)).compat_bucket();
        let source = match self.place {
            Place::Store { registry, .. } => Source::Registry(names.text(registry).into()),
            Place::Git { record, .. } => return names.text(record).to_owned(),
            Place::Member | Place::Path => Source::Path(names.text(self.dir).to_owned()),
        };
        resolve::identity(&source, names.text(self.package.name), bucket)
    }

    /// Whether its library is a proc macro, so that it builds for the host.
    fn host(&self) -> bool {
        self.lib
            .is_some_and(|lib| self.package.crates[lib].kind == CrateKind::ProcMacro)
    }
}

/// Where a unit builds, and the index of its target facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Target {
    role: Role,
    facts: usize,
    /// The index of the facts of the host of its compiler.
    host: usize,
    /// The index of the cfgs that an artifact entry gives its program ([`Walk::given`]). The host takes none.
    given: usize,
}

impl Target {
    /// The second facts of a walk: the requested target, or the host when the target has its own compiler.
    const REQUESTED: Self = Self {
        role: Role::Target,
        facts: 1,
        host: 0,
        given: 0,
    };

    /// The host of its compiler.
    const fn host(self) -> Self {
        Self {
            role: Role::Host,
            facts: self.host,
            host: self.host,
            given: 0,
        }
    }

    /// Build scripts build for the host, also within a foreign artifact context.
    fn for_crate(self, kind: CrateKind) -> Self {
        if kind == CrateKind::Build { self.host() } else { self }
    }
}

/// The cfgs of the profile `name` of `profiles` ([`profile::cfgs`]), by their symbols.
fn cfgs(cx: &Cx<'_>, profiles: &[Profile], name: &str) -> Result<Vec<Sym>, Failure> {
    (profile::cfgs(profiles, name)).map(|cfg| cx.intern(cfg)).collect()
}

/// A compiler of a walk, with the profile of the units that it builds.
#[derive(Clone)]
struct Compiler {
    selection: Selection,
    /// The profile that the context names. None for that of the request.
    profile: Option<String>,
    /// The cfgs of its profile, which each crate of the target role compiles with.
    cfgs: Vec<Sym>,
    /// The digest of its identity, zero in a first walk.
    identity: B3,
    /// Its release, 0.0.0 in a first walk.
    release: Version,
    /// Its `commit-date`, which rustversion reads. None in a first walk, and for a toolchain that gives none.
    date: Option<String>,
    /// The index of the facts of its host. A context that names a compiler which another one loaded for the same
    /// profile takes those of that one.
    host: usize,
}

impl Compiler {
    fn of(
        selection: &Selection,
        (profile, cfgs): (Option<String>, Vec<Sym>),
        toolchain: &toolchain::Toolchain,
        host: usize,
    ) -> Self {
        let date = (toolchain.identity.field("commit-date")).filter(|&date| date != "unknown");
        Self {
            selection: selection.clone(),
            profile,
            cfgs,
            identity: toolchain.identity.digest(),
            release: toolchain.release.clone(),
            date: date.map(str::to_owned),
            host,
        }
    }

    /// Its name in a message: its channel and its release.
    fn label(&self) -> String {
        let channel = self.selection.channel.as_deref().unwrap_or("stable");
        format!("`{channel}` (rustc {})", self.release)
    }
}

/// A package in one context of a walk: one feature set for each package, target, scope, and domain.
struct Node {
    package: usize,
    target: Target,
    /// The dev scope: the closure of the test roots, where `[test-deps]` apply.
    dev: bool,
    domain: usize,
    features: Vec<(Sym, Cause)>,
    /// How many of `features` have applied their entries.
    expanded: usize,
    /// The optional dependencies that an enabled `dep:` names.
    optional: Vec<Sym>,
    /// The dependency, its feature, and the declaring feature. A command-line request has no declaring feature.
    weak: Vec<(Sym, Sym, Option<Sym>)>,
    /// The `x?` entries of enabled features: the dependency, and the feature that wrote the entry.
    implied: Vec<(Sym, Sym)>,
    cfg: Vec<Sym>,
    /// The crates that it builds: the index, and whether rustc builds it as a test harness.
    crates: Vec<(usize, bool)>,
    /// File edges of its dependency entries, selected before feature checks.
    files: Vec<File>,
    /// Root crates that wait for a feature that their `requires` names.
    waiting: Vec<(usize, bool)>,
    /// Each dependency that its crates link, with the node of its library.
    linked: Vec<(Sym, usize)>,
    queued: bool,
    /// Whether a third-party node has taken its domain set.
    seeded: bool,
    /// Whether a crate of the request starts in it.
    root: bool,
}

/// An artifact edge before its producer has a unit.
#[derive(Clone, Copy, PartialEq, Eq)]
struct File {
    dep: usize,
    target: Target,
    node: usize,
    krate: usize,
}

/// A node and the index of a dependency in its package.
type PendingEdge = (usize, usize);

/// A walk to the fixed point of features.
struct Walk {
    root: Root,
    /// Each compiler by the context that names it, with that of the request at 0. The first node of a context loads its
    /// compiler ([`Walk::compiler`]).
    compilers: FastMap<usize, Compiler>,
    /// The `rust-version` of an MSRV context: each edge binds in its named solution, and each package
    /// that the walk reaches must build with its compiler. A context with its own compiler takes neither
    /// ([`Walk::bound`]).
    msrv: Option<Version>,
    /// The domain whose sets the walk gives ([`DomainFeatures`]). Such a walk loads no other compiler
    /// ([`Outline::apart`]).
    within: Option<usize>,
    /// Whether the plan leaves out each crate of a compiler that the store lacks ([`Partial`]).
    partial: bool,
    /// For an installed program, the place of its package and the directory of the workspace that gives its profiles
    /// ([`ProgramProfile`]).
    program: Option<(Place, PathBuf)>,
    /// The facts of the host and those of the requested target for the compiler of the request, then the others, each
    /// with its key in `compilers`. None in a first walk ([`Walk::first`]).
    facts: Vec<(usize, Value<Facts>)>,
    /// The target of the request. Its compiler is that of the request, or that of its `[target]` entry.
    requested: Target,
    names: Arc<Names>,
    default: Sym,
    /// `[policy] unify-exempt`: third-party packages that take only what the request enables.
    exempt: Vec<String>,
    /// On a Linux host, the package `rustix` and the cfg that each node of it on the host takes: `rustix_use_libc`.
    /// Its calls then use the C library. The tracer thus sees files that proc macros or build scripts read through
    /// that library.
    rustix: Option<(Sym, Sym)>,
    pkgs: Vec<Pkg>,
    members: FastMap<Sym, usize>,
    /// The executable of each selected task before the slots have unit IDs.
    generators: Vec<(Slot, Option<Sym>, Generator)>,
    /// The first map serves shared domains. Independent workspaces have their own member paths.
    paths: Vec<Option<FastMap<String, usize>>>,
    /// The linked package by its stored directory and source. Identical bytes can come from different origins.
    trees: FastMap<(Sym, Sym), usize>,
    /// Each registry whose trees that the store lacks wait for their download, in place of SR4001.
    fetches: Vec<String>,
    /// The root `[registries]`: each alternative registry and the URL of its index.
    registries: Vec<(String, String)>,
    /// The condition of each root `[target]` entry with a legacy `--cfg`, and the names of its cfgs.
    global: Vec<(Condition, Vec<String>)>,
    /// Whether the profile of the request is based on `fuzz`. Its flags stand for the `RUSTFLAGS` of cargo-fuzz, which
    /// Cargo gives to `rustc --print cfg`, so `fuzzing` holds on the target role.
    fuzzing: bool,
    /// Each tree that the walk needs and the store lacks, which no download has yet.
    missing: Vec<Tree>,
    /// Git revision trees that the walk needs, the store lacks, and no acquisition owns yet. Gives
    /// their store directories, origins, and revisions.
    missing_git: Vec<(String, String, crate::vcs::Revision)>,
    /// The new locked edges of this round, by node and dependency index.
    pending: Vec<PendingEdge>,
    /// The package paths and edges that wait for each source tree.
    waiting: FastMap<String, Vec<(String, PendingEdge)>>,
    /// The solution of each domain that an edge binds in, as the plan reads it.
    solved: FastMap<usize, Solved>,
    /// The package that each edge to a package outside the workspace binds: by the package, the domain, and the index
    /// of the edge.
    bound: FastMap<(usize, usize, usize), Option<usize>>,
    /// The lock file of each domain.
    files: Vec<String>,
    /// The package of each `links` value of each domain, from the packages outside the workspace that the walk checked.
    linked: FastMap<(usize, Sym), usize>,
    /// Each `cfg` list of an artifact entry, after the empty one. It reaches each crate of the program for its target, as
    /// `RUSTFLAGS` reach them in a build of the program alone.
    given: Vec<Vec<Sym>>,
    nodes: Vec<Node>,
    index: FastMap<(usize, Target, bool, usize), usize>,
    queue: Vec<usize>,
    /// The domain sets that seed third-party nodes, by domain and scope. `None` in the domain context and in an
    /// isolated request.
    floor: Option<FastMap<(usize, bool, bool), Floor>>,
    /// Whether the request builds fixtures ([`Request::fixtures`]).
    fixtures: bool,
    /// Each test that a `ui` crate replaces, in the crate that holds it, for `Units::replaced`.
    replaced: Vec<ReplacedTest>,
    errors: Vec<Diagnostic>,
}

impl Walk {
    /// A walk over the members of the project at `root` with the toolchain of `selection`, for `target` (the host when
    /// `None`) with `sanitizer`, in the MSRV context of `msrv`. SR4005 for a target outside a declared target set.
    async fn new(
        cx: &mut Cx<'_>,
        root: &Root,
        (selection, target, msrv): (&Selection, (Option<&str>, Option<Sanitizer>), Option<&Version>),
        members: bool,
    ) -> Result<Self, Failure> {
        let outline = cx.get::<Load>(root).await?;
        let shared = (outline.shared(target.0), target.1);
        let platform = toolchain::platform(cx, selection.clone(), shared).await?;
        let triple = target.0.unwrap_or(&platform.target.target).to_owned();
        if members {
            declared(outline.targets(0), &platform.target.target)?;
        }
        let mut walk = Self::first(cx, root, (selection, msrv), members).await?;
        let linux = platform.host.has("target_os", Some("linux"));
        walk.rustix = match linux {
            true => Some((cx.intern("rustix")?, cx.intern("rustix_use_libc")?)),
            false => None,
        };
        let compiler = Compiler::of(
            selection,
            (None, Vec::new()),
            &platform.toolchain,
            Target::REQUESTED.host,
        );
        walk.compilers.insert(0, compiler);
        walk.facts = vec![(0, platform.host), (0, platform.target)];
        let context = outline.context(0, &triple);
        if members && context != 0 {
            if let Some(sanitizer) = target.1.filter(|_| outline.custom(context).is_some()) {
                return Err(toolchain::refused(sanitizer, &triple, &[]));
            }
            walk.requested = walk.at(cx, 0, (context, Role::Target, triple)).await?;
        }
        Ok(walk)
    }

    /// A walk over the members of the project at `root` with no facts of its toolchain, while the operation installs
    /// it. It follows only unconditional edges, seeds no domain set, and takes no artifact. Thus, every
    /// downloaded tree is one that a walk with facts reads. It makes no unit: the plan comes from a walk with the
    /// facts.
    async fn first(
        cx: &mut Cx<'_>,
        root: &Root,
        (selection, msrv): (&Selection, Option<&Version>),
        members: bool,
    ) -> Result<Self, Failure> {
        let outline = cx.get::<Load>(root).await?;
        let compiler = Compiler {
            selection: selection.clone(),
            profile: None,
            cfgs: Vec::new(),
            identity: B3::from_bytes([0; 32]),
            release: Version::new(0, 0, 0),
            date: None,
            host: Target::REQUESTED.host,
        };
        let mut walk = Self {
            root: root.clone(),
            compilers: [(0, compiler)].into_iter().collect(),
            msrv: msrv.cloned(),
            within: None,
            partial: cx.lent::<Partial>().is_some(),
            program: None,
            facts: Vec::new(),
            requested: Target::REQUESTED,
            names: Arc::clone(cx.names()),
            default: cx.intern("default")?,
            exempt: outline.settings.unify_exempt.clone(),
            rustix: None,
            pkgs: Vec::new(),
            members: FastMap::default(),
            paths: outline
                .domains
                .iter()
                .enumerate()
                .map(|(of, domain)| (of == 0 || domain.root.is_some()).then(FastMap::default))
                .collect(),
            trees: FastMap::default(),
            generators: Vec::new(),
            fetches: Vec::new(),
            registries: outline.settings.registries.clone(),
            fuzzing: false,
            global: (outline.settings.targets.iter())
                .filter_map(|entry| {
                    let flags = entry.rustflags.iter().map(String::as_str);
                    let cfgs: Vec<String> = crate::project::cfgs(flags).map(str::to_owned).collect();
                    (!cfgs.is_empty()).then(|| (entry.condition.clone(), cfgs))
                })
                .collect(),
            missing: Vec::new(),
            missing_git: Vec::new(),
            pending: Vec::new(),
            waiting: FastMap::default(),
            solved: FastMap::default(),
            bound: FastMap::default(),
            files: (outline.domains.iter().enumerate())
                .map(|(index, domain)| resolve::file(index, &domain.name))
                .collect(),
            linked: FastMap::default(),
            given: vec![Vec::new()],
            nodes: Vec::new(),
            index: FastMap::default(),
            queue: Vec::new(),
            floor: None,
            fixtures: false,
            replaced: Vec::new(),
            errors: Vec::new(),
        };
        if !members {
            return Ok(walk);
        }
        for (dir, &domain) in outline.packages.iter().zip(&outline.package_domains) {
            cx.cooperate().await;
            let package = cx.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await?;
            walk.members.insert(package.name, walk.pkgs.len());
            walk.pkgs.push(Pkg::new(cx, package, Place::Member, Some(domain))?);
        }
        Ok(walk)
    }

    /// The index of the host facts of the compiler of `context`. The first call for a context loads its compiler
    /// with these facts. A context that names no compiler takes that of the request, and a first walk loads none.
    async fn compiler(&mut self, cx: &mut Cx<'_>, context: usize) -> Result<usize, Failure> {
        if let Some(compiler) = self.compilers.get(&context) {
            return Ok(compiler.host);
        }
        if self.facts.is_empty() {
            return Ok(Target::REQUESTED.host);
        }
        let named = cx.get::<NamedCompiler>(&(self.root.clone(), context)).await?;
        let outline = cx.get::<Load>(&self.root).await?;
        let profile = outline.named(context).1.cloned();
        if named.is_none() && profile.is_none() {
            self.compilers.insert(context, self.compilers[&0].clone());
            return Ok(Target::REQUESTED.host);
        }
        let selection = (*named).as_ref().unwrap_or_else(|| &self.compilers[&0].selection);
        let platform = beside(cx, selection).await?;
        let identity = platform.toolchain.identity.digest();
        let known = (self.compilers.values()).find(|known| known.identity == identity && known.profile == profile);
        let host = known.map_or(self.facts.len(), |known| known.host);
        if host == self.facts.len() {
            self.facts.push((context, platform.host));
        }
        let cfgs = match &profile {
            Some(name) => cfgs(cx, &outline.settings.profiles, name)?,
            None => self.compilers[&0].cfgs.clone(),
        };
        let compiler = Compiler::of(selection, (profile, cfgs), &platform.toolchain, host);
        self.compilers.insert(context, compiler);
        Ok(host)
    }

    /// Whether the plan leaves out the crates of `context`, because the store lacks their compiler ([`Partial`]).
    async fn leaves(&self, cx: &mut Cx<'_>, context: usize) -> Result<bool, Failure> {
        if !self.partial {
            return Ok(false);
        }
        match &*cx.get::<NamedCompiler>(&(self.root.clone(), context)).await? {
            Some(selection) => toolchain::absent(cx, selection).await,
            None => Ok(false),
        }
    }

    /// Gives the compiler of the request the cfgs of the profile `name` of `profiles`.
    fn profiled(&mut self, cx: &Cx<'_>, profiles: &[Profile], name: &str) -> Result<(), Failure> {
        let cfgs = cfgs(cx, profiles, name)?;
        self.compilers.entry(0).and_modify(|compiler| compiler.cfgs = cfgs);
        Ok(())
    }

    /// The compiler of `context`: its own, or that of the request.
    fn compiler_of(&self, context: usize) -> &Compiler {
        (self.compilers.get(&context)).unwrap_or_else(|| &self.compilers[&0])
    }

    /// The context of the compiler of `target`, or that of the request in a first walk.
    fn context(&self, target: Target) -> usize {
        self.facts.get(target.host).map_or(0, |(context, _)| *context)
    }

    /// The context and the triple of the crates of `domain` for the role of `target`: that of the domain, else that of
    /// `target`. The host takes the compiler of the domain.
    fn machine(&self, outline: &Outline, domain: usize, target: Target) -> (usize, String) {
        let triple = &self.facts[target.facts].1.target;
        if target.role == Role::Host {
            return (domain, triple.clone());
        }
        let triple = outline.domains[domain].target.as_ref().unwrap_or(triple);
        (outline.context(domain, triple), triple.clone())
    }

    /// `target` for the compiler of the crates of `domain`: the same role, and the triple of [`Walk::machine`].
    async fn on(&mut self, cx: &mut Cx<'_>, domain: usize, target: Target) -> Result<Target, Failure> {
        if self.facts.is_empty() {
            return Ok(target);
        }
        let (context, triple) = self.machine(&*cx.get::<Load>(&self.root).await?, domain, target);
        self.at(cx, domain, (context, target.role, triple)).await
    }

    /// The target `triple` of `role` for the crates of `domain`, with the compiler of `context`.
    async fn at(
        &mut self,
        cx: &mut Cx<'_>,
        domain: usize,
        (context, role, triple): (usize, Role, String),
    ) -> Result<Target, Failure> {
        let host = self.compiler(cx, context).await?;
        if role == Role::Host {
            return Ok(Target {
                host,
                ..Target::REQUESTED
            }
            .host());
        }
        declared(cx.get::<Load>(&self.root).await?.targets(domain), &triple)?;
        self.slot(cx, host, triple).await
    }

    /// The target `triple` of the target role, for the compiler whose host facts are at `host`. Each target takes the
    /// sanitizer of the requested one, and the host none. A custom toolchain takes none either, because no sanitizer
    /// watches the machine of a vendor. The host keeps its own facts, also with the same triple, because the settings
    /// of `--target` do not reach it.
    async fn slot(&mut self, cx: &mut Cx<'_>, host: usize, triple: String) -> Result<Target, Failure> {
        let compiler = self.facts[host].0;
        let released = self.compilers[&compiler].selection.custom.is_none();
        let sanitizer = (self.facts[Target::REQUESTED.facts].1.sanitizer).filter(|_| released);
        let same = |(at, (of, facts)): (usize, &(usize, Value<Facts>))| {
            at != host && *of == compiler && facts.target == triple && facts.sanitizer == sanitizer
        };
        let facts = match self.facts.iter().enumerate().position(same) {
            Some(index) => index,
            None => {
                let key = (self.compilers[&compiler].selection.clone(), triple, sanitizer);
                let facts = cx.get::<toolchain::Target>(&key).await?;
                self.facts.push((compiler, facts));
                self.facts.len() - 1
            }
        };
        Ok(Target {
            role: Role::Target,
            facts,
            host,
            given: 0,
        })
    }

    /// The `rust-version` of the MSRV context for `context`. None for a context with its own compiler.
    fn bound(&self, context: usize) -> Option<&Version> {
        (self.msrv.as_ref()).filter(|_| self.compiler_of(context).identity == self.compilers[&0].identity)
    }

    /// Loads the tool root from its verified source and follows only the dependencies of its own solution.
    async fn tool<'e>(
        &mut self,
        cx: &mut Cx<'e>,
        selector: &str,
        binary: Option<&String>,
        trees: Option<&mut Trees<'e>>,
    ) -> Result<(Roots, Vec<Profile>), Failure> {
        let root = self.root.clone();
        let lock = cx
            .get::<resolve::ToolSolution>(&(root.clone(), selector.to_owned()))
            .await?;
        let malformed = || {
            vec![Diagnostic::error(
                "SR6007",
                format!("tool `{selector}` has no valid root package"),
            )]
        };
        let record = resolve::ToolSolution::root(&lock, selector)?;
        let (name, _, source) = resolve::identity_of(&record.identity).ok_or_else(malformed)?;
        let registry_tree = |registry: &str| -> Result<Tree, Failure> {
            let checksum = record.checksum.ok_or_else(malformed)?;
            Ok(Tree {
                registry: registry.to_owned(),
                dir: crate::store::source_dir(&name, &record.version, &checksum),
                name: name.clone(),
                version: record.version.clone(),
                checksum,
            })
        };
        let source_dir = match &source {
            Source::Registry(registry) => Some(registry_tree(registry)?.dir),
            Source::Git { .. } => {
                let tree = crate::store::git_dir(record.revision.as_deref().ok_or_else(malformed)?);
                Some(
                    record
                        .dir
                        .as_ref()
                        .map_or_else(|| tree.clone(), |dir| format!("{tree}/{dir}")),
                )
            }
            Source::Path(_) => None,
        };
        if let (Some(dir), Some(trees)) = (&source_dir, trees)
            && let Err(errors) = cx.get::<Acquired>(dir).await
        {
            if errors.iter().any(|error| error.code != "SR4001") {
                return Err(errors);
            }
            match &source {
                Source::Registry(registry) => trees.want(registry_tree(registry)?),
                Source::Git { url, .. } => {
                    let revision = record
                        .revision
                        .as_deref()
                        .and_then(crate::vcs::Revision::parse)
                        .ok_or_else(malformed)?;
                    trees.want_git(crate::store::git_dir(&revision.to_string()), url, revision);
                }
                Source::Path(_) => {}
            }
            let (_, result) = trees.next().await.ok_or(errors)?;
            result.map_err(|error| vec![error])?;
            let manifest = cx.store().ok_or_else(malformed)?.join(dir).join("Cargo.toml");
            cx.renew::<FileDigest>(&manifest).await?;
        }
        let package = match &source {
            Source::Path(dir) => Some(self.external(cx, dir, 0).await?),
            Source::Registry(registry) => {
                self.tree(
                    cx,
                    None,
                    registry,
                    &name,
                    (&record.version, &record.checksum.ok_or_else(malformed)?),
                )
                .await?
            }
            Source::Git { .. } => {
                self.git_tree(
                    cx,
                    None,
                    &source,
                    (record.revision.as_deref().ok_or_else(malformed)?, record.dir.as_deref()),
                    &record.identity,
                )
                .await?
            }
        };
        let Some(at) = package else {
            return Err(std::mem::take(&mut self.errors));
        };
        let request = cx.get::<resolve::ToolBindings>(&root).await?;
        let pkg = &self.pkgs[at];
        let selected = {
            let names = cx.names().read();
            if names.text(pkg.package.name) != name || pkg.package.version.as_deref() != Some(&record.version) {
                return Err(vec![Diagnostic::error(
                    "SR4007",
                    format!("the source of tool `{name}` disagrees with its locked name or version"),
                )]);
            }
            let bins = pkg.roots(|kind| kind == CrateKind::Bin, false);
            let wanted = binary
                .map(String::as_str)
                .or_else(|| pkg.package.default_run.map(|id| names.text(id)));
            let mut matching = bins
                .iter()
                .filter(|(index, _)| wanted.is_none_or(|name| names.text(pkg.package.crates[*index].name) == name));
            matching
                .next()
                .copied()
                .filter(|_| matching.next().is_none())
                .ok_or_else(|| {
                    vec![
                        Diagnostic::error("SR4006", format!("tool `{name}` needs one executable"))
                            .help("select a tool executable with `--bin <name>`"),
                    ]
                })?
        };
        self.solved.insert(0, Solved::new(lock, request));
        let default = [(self.default, Cause::Request)];
        let roots = (self.start((at, self.requested), &[selected], &default), Vec::new());
        let dir = self.names.read().text(self.pkgs[at].dir).to_owned();
        let (base, top) = match &source {
            Source::Path(_) => (Arc::clone(&self.root.dir), None),
            Source::Registry(_) | Source::Git { .. } => {
                let top = crate::store::git_tree_of(&dir).unwrap_or(&dir);
                (Arc::from(cx.store().ok_or_else(malformed)?), Some(PathBuf::from(top)))
            }
        };
        let own = cx.get::<ProgramProfile>(&(base, PathBuf::from(&dir), top)).await?;
        self.program = Some((self.pkgs[at].place, own.0.clone()));
        Ok((roots, own.1.clone()))
    }

    /// Whether `pkg` belongs to the project of the plan: a member, or for an installed program, a package of its
    /// workspace.
    fn first_party(&self, pkg: &Pkg) -> bool {
        pkg.domain.is_some()
            || self.program.as_ref().is_some_and(|(place, dir)| {
                std::mem::discriminant(place) == std::mem::discriminant(&pkg.place)
                    && Path::new(self.names.read().text(pkg.dir)).starts_with(dir)
            })
    }

    /// The domain context roots of one scope. Includes each `domain` member at its `default`, or only those that
    /// `defaults` names. Each crate uses dev scope when `dev` holds, otherwise the other scope.
    async fn domain(
        &mut self,
        cx: &mut Cx<'_>,
        (domain, dev): (usize, bool),
        defaults: Option<&[String]>,
    ) -> Result<(), Failure> {
        self.within = Some(domain);
        let requested = self.on(cx, domain, self.requested).await?;
        let packages: Vec<usize> = match defaults {
            Some(names) => (names.iter())
                .filter_map(|name| self.members.get(&self.names.read().get(name.as_bytes())?).copied())
                .collect(),
            None => (0..self.pkgs.len()).collect(),
        };
        for package in packages {
            if self.pkgs[package].domain != Some(domain) {
                continue;
            }
            self.pkgs[package].selected = true;
            let mut crates = self.pkgs[package].roots(|kind| kind != CrateKind::Build, false);
            let package_crates = &self.pkgs[package].package.crates;
            crates.retain(|&(index, harness)| (harness || package_crates[index].kind.dev()) == dev);
            let default = [(self.default, Cause::Request)];
            self.start((package, requested), &crates, &default);
        }
        Ok(())
    }

    /// Select each host program in the same graph as its consumers. A program can have inputs of its own.
    async fn generators<'e>(
        &mut self,
        cx: &mut Cx<'e>,
        outline: &Outline,
        (products, workspace): (bool, bool),
        mut trees: Option<&mut Trees<'e>>,
    ) -> Result<(), Failure> {
        let root = &outline.settings.generators;
        if root.is_empty() && self.pkgs.iter().all(|p| p.package.generators.is_empty()) {
            return Ok(());
        }
        if let Some(task) = root.iter().find(|task| task.private()) {
            return Err(vec![Diagnostic::error(
                "SR1003",
                format!("task `{}` needs a package for its private outputs", task.name),
            )]);
        }
        let mut pending: Vec<_> = root
            .iter()
            .filter(|_| products && workspace)
            .map(|task| (None, task.clone()))
            .collect();
        let mut selected = FastSet::default();
        // Each pass visits at least one new member or finishes.
        let mut first = 0;
        loop {
            for node in &self.nodes[first..] {
                let package = &self.pkgs[node.package];
                if package.domain.is_none() || !selected.insert(node.package) {
                    continue;
                }
                for task in &package.package.generators {
                    if task.private() || products && package.selected {
                        pending.push((Some(package.package.name), task.clone()));
                    }
                }
            }
            if pending.is_empty() {
                return Ok(());
            }
            first = self.nodes.len();
            for (owner, task) in pending.drain(..) {
                let program = &task.run[0];
                let bin = cx.names().read().get(program.as_bytes());
                let mut matches = self
                    .pkgs
                    .iter()
                    .enumerate()
                    .filter(|(_, pkg)| pkg.domain.is_some())
                    .flat_map(|(p, pkg)| {
                        pkg.package.crates.iter().enumerate().filter_map(move |(k, krate)| {
                            (krate.kind == CrateKind::Bin && Some(krate.name) == bin).then_some((p, k))
                        })
                    });
                let (Some((p, k)), None) = (matches.next(), matches.next()) else {
                    return Err(vec![Diagnostic::error(
                        "SR4003",
                        format!("task `{}` needs one workspace binary named `{program}`", task.name),
                    )]);
                };
                let features = [(self.default, Cause::Request)];
                let (node, _) = self.root((p, self.requested.host()), (k, false), (false, &features));
                self.generators.push(((node, k, false), owner, task));
            }
            self.fetch(cx, trees.as_deref_mut()).await?;
        }
    }

    /// The roots of `request`, which names the features `named`: the units that it names, as a node and a crate. Then,
    /// when `runs_doctests`, the doctests that it runs, each as the node and the crate of its library. `fuzzing` says
    /// whether its profile is based on `fuzz`.
    async fn request(
        &mut self,
        cx: &mut Cx<'_>,
        (request, roots): (&Request, &[String]),
        (named, runs_doctests, fuzzing): (&[String], bool, bool),
    ) -> Result<Roots, Failure> {
        self.fuzzing = fuzzing;
        let mut packages = Vec::new();
        for name in roots {
            let known = cx.names().read().get(name.as_bytes());
            match known.and_then(|sym| self.members.get(&sym)) {
                Some(&package) => packages.push(package),
                None => self.error("SR4003", format!("no member is named `{name}`")),
            }
        }
        if roots.is_empty() {
            packages.extend(0..self.pkgs.len());
        }
        let (mut roots, mut doctested) = (Vec::new(), Vec::new());
        let feature_names: Vec<_> = named
            .iter()
            .map(|text| {
                let (owner, feature) = text.split_once('/').unwrap_or(("", text));
                Ok((owner, cx.intern(feature)?))
            })
            .collect::<Result<_, Failure>>()?;
        let mut found = vec![false; named.len()];
        let mut taken = vec![false; request.crates.len()];
        for &package in &packages {
            self.pkgs[package].selected = true;
            let domain = self.pkgs[package].domain.unwrap_or_default();
            // The compiler of an MSRV context proves the `rust-version` of its roots, also where a domain or a target
            // names one.
            if self.msrv.is_some() {
                let (context, _) = self.machine(&*cx.get::<Load>(&self.root).await?, domain, self.requested);
                self.compilers.insert(context, self.compilers[&0].clone());
            } else if self.partial {
                let (context, _) = self.machine(&*cx.get::<Load>(&self.root).await?, domain, self.requested);
                if self.leaves(cx, context).await? {
                    continue;
                }
            }
            let requested = self.on(cx, domain, self.requested).await?;
            // The plan of `sr test` checks each test that a `ui` crate replaces, and holds no test harness of a crate
            // whose each test a `ui` crate replaces.
            let whole = match request.tests {
                true => self.replaced(cx, package).await,
                false => Vec::new(),
            };
            let pkg = &self.pkgs[package];
            let mut features = Vec::new();
            if request.default_features {
                features.push((self.default, Cause::Request));
            }
            if request.all_features {
                features.extend(pkg.features.iter().map(|&(name, _)| (name, Cause::Request)));
            }
            let names = cx.names().read();
            let mut forwarded = Vec::new();
            for (&(owner, feature), found) in feature_names.iter().zip(&mut found) {
                if owner.is_empty() || names.text(pkg.package.name) == owner {
                    if pkg.features.iter().any(|&(name, _)| name == feature) {
                        features.push((feature, Cause::Request));
                        *found = true;
                    }
                } else if let Some(dep) = pkg.package.deps.iter().find(|dep| names.text(dep.name) == owner) {
                    forwarded.push((dep.name, feature, None));
                    if dep.spec().optional && pkg.features.iter().any(|&(name, _)| name == dep.name) {
                        features.push((dep.name, Cause::Request));
                    }
                    *found = true;
                }
            }
            let mut crates = pkg.roots(|kind| request.kinds.contains(&kind), request.each_kind);
            crates.retain(|&(index, _)| {
                let name = names.text(pkg.package.crates[index].name);
                let mut named = false;
                for (wanted, taken) in request.crates.iter().zip(&mut taken) {
                    let matches = match wanted.split_once('/') {
                        Some((owner, bin)) => owner == names.text(pkg.package.name) && bin == name,
                        None => wanted == name,
                    };
                    if matches {
                        (*taken, named) = (true, true);
                    }
                }
                named || request.crates.is_empty()
            });
            crates.retain(|&(index, harness)| !(harness && whole.contains(&index)));
            let library = doctests(&pkg.package);
            drop(names);
            let first = roots.len();
            roots.extend(self.start((package, requested), &crates, &features));
            // The doctests of a library link it as a test crate does: in the dev scope. They link the inputs of its test
            // harness too, so the walk follows them, also when `test = false` keeps the harness out of the roots.
            if let Some(lib) = library.filter(|_| runs_doctests) {
                let (node, krate) = self.root((package, requested), (lib, false), (true, &features));
                self.activate(node, (lib, true));
                roots.push((node, krate));
                doctested.push((node, lib));
            }
            if !forwarded.is_empty() {
                for &(node, _) in &roots[first..] {
                    let node = &mut self.nodes[node];
                    for &entry in &forwarded {
                        if !node.weak.contains(&entry) {
                            node.optional.push(entry.0);
                            node.weak.push(entry);
                        }
                    }
                }
            }
        }
        for (feature, found) in named.iter().zip(found) {
            if !found {
                self.error("SR4003", format!("no root package declares the feature `{feature}`"));
            }
        }
        // Each crate that the request names is a root crate of its kinds, such as a fuzz crate of `sr fuzz <crate>`.
        let kinds: Vec<&str> = request.kinds.iter().map(|kind| kind.as_str()).collect();
        for (name, _) in request.crates.iter().zip(taken).filter(|(_, taken)| !taken) {
            let message = format!("no root package has the {} crate `{name}`", kinds.join(" or "));
            self.error("SR4003", message);
        }
        Ok((roots, doctested))
    }

    /// Checks each test of the root package `package` that a `ui` crate replaces, and gives
    /// each crate whose each test a `ui` crate replaces. A replaced test is a test of the one crate of its name that can
    /// hold a test of libtest and whose root file holds it. `Units::replaced` names that crate. SR1034 when no such file
    /// holds it and each one reads, and when its set does not cover it. SR1035 when more than one such file holds it.
    async fn replaced(&mut self, cx: &mut Cx<'_>, package: usize) -> Vec<usize> {
        let package = Value::clone(&self.pkgs[package].package);
        let replaced = &package.replaced;
        // For each replaced test: each crate whose root file holds it, with that file and the first difference of its
        // set, whether a root file that does not read can hold it, and each root file.
        let mut holders = vec![Vec::new(); replaced.len()];
        let (mut unread, mut files) = (vec![false; replaced.len()], vec![Vec::new(); replaced.len()]);
        let mut whole = Vec::new();
        for (index, krate) in package.crates.iter().enumerate() {
            let named: Vec<usize> = (0..replaced.len())
                .filter(|&at| replaced[at].krate == krate.name)
                .collect();
            if named.is_empty() || !krate.libtest() {
                continue;
            }
            let (path, requires): (String, Vec<String>) = {
                let names = cx.names().read();
                let requires = krate.requires.iter().map(|&feature| names.text(feature).to_owned());
                (names.text(krate.path).to_owned(), requires.collect())
            };
            let file = display(&package.dir, &path);
            let tests = (named.iter())
                .map(|&at| (replaced[at].test.clone(), replaced[at].set.clone()))
                .collect();
            let key = (
                (self.root.dir.join(&package.dir).join(&path), krate.edition),
                file.clone(),
                (requires, tests),
            );
            match cx.get::<ReplacedTests>(&key).await {
                Ok(read) => match &*read {
                    Some((held, all)) => {
                        for (&at, (holds, cause)) in named.iter().zip(held) {
                            if *holds {
                                holders[at].push((krate, file.clone(), cause.clone()));
                            }
                        }
                        if *all {
                            whole.push(index);
                        }
                    }
                    // The compile of a file that does not read gives the error.
                    None => named.iter().for_each(|&at| unread[at] = true),
                },
                // A file that the query cannot read gives its own errors, and no SR1034.
                Err(errors) => {
                    named.iter().for_each(|&at| unread[at] = true);
                    errors.into_iter().for_each(|error| self.report(error));
                }
            }
            for &at in &named {
                files[at].push(format!("`{file}`"));
            }
        }
        for (at, test) in replaced.iter().enumerate() {
            let error = match &holders[at][..] {
                [] if unread[at] => None,
                [] => {
                    let cause = format!(
                        "no `#[test] fn` of that name is at the top level of {} or in a module that the file holds inline",
                        files[at].join(" or ")
                    );
                    Some(unreplaced(&cx.names().read(), test, cause))
                }
                [(krate, _, cause)] => {
                    let held = (package.name, test.ui);
                    self.replaced.push((held, (krate.name, krate.kind), test.test.clone()));
                    cause.clone().map(|cause| unreplaced(&cx.names().read(), test, cause))
                }
                more => {
                    let held: Vec<String> = more.iter().map(|(_, file, _)| format!("`{file}`")).collect();
                    Some(ambiguous(&cx.names().read(), test, &held))
                }
            };
            if let Some(error) = error {
                self.report(error);
            }
        }
        whole
    }

    /// Starts `crates` of a root package with `features`: the test kinds and test harnesses in the dev scope. `requested`
    /// is the requested target for the compiler of the domain of the package.
    fn start(
        &mut self,
        (package, requested): (usize, Target),
        crates: &[(usize, bool)],
        features: &[(Sym, Cause)],
    ) -> Vec<(usize, (usize, bool))> {
        let mut roots = Vec::with_capacity(crates.len());
        for &(index, harness) in crates {
            let dev = harness || self.pkgs[package].package.crates[index].kind.dev();
            roots.push(self.root((package, requested), (index, harness), (dev, features)));
        }
        roots
    }

    /// Starts the crate `index` of a root package as [`Walk::start`] does, and whether rustc builds it as a test harness,
    /// with `features`, in the dev scope when `dev` holds.
    fn root(
        &mut self,
        (package, requested): (usize, Target),
        (index, harness): (usize, bool),
        (dev, features): (bool, &[(Sym, Cause)]),
    ) -> (usize, (usize, bool)) {
        let domain = self.pkgs[package].domain.unwrap_or_default();
        // A proc-macro library runs on the host. The other crates of its package run on the target, as in Cargo.
        let krate = &self.pkgs[package].package.crates[index];
        let target = if krate.crate_types.has(krate.kind, "proc-macro") {
            requested.host()
        } else {
            requested
        };
        let node = self.node((package, target, dev, domain));
        self.nodes[node].root = true;
        for &(feature, cause) in features {
            self.enable(node, feature, cause);
        }
        self.activate(node, (index, harness));
        (node, (index, harness))
    }

    /// The node of `package` in a context, made and queued when new.
    fn node(&mut self, key: (usize, Target, bool, usize)) -> usize {
        let (package, target, dev, domain) = key;
        if let Some(&node) = self.index.get(&key) {
            return node;
        }
        let node = self.nodes.len();
        self.nodes.push(Node {
            package,
            target,
            dev,
            domain,
            features: Vec::new(),
            expanded: 0,
            optional: Vec::new(),
            weak: Vec::new(),
            implied: Vec::new(),
            cfg: Vec::new(),
            crates: Vec::new(),
            files: Vec::new(),
            waiting: Vec::new(),
            linked: Vec::new(),
            queued: false,
            seeded: false,
            root: false,
        });
        if let Some((rustix, cfg)) = self.rustix
            && target.role == Role::Host
            && self.pkgs[package].package.name == rustix
        {
            self.nodes[node].cfg.push(cfg);
        }
        self.index.insert(key, node);
        self.queue(node);
        node
    }

    /// Seeds a new third-party node from the domain set of its package, unless it is exempt. A fixture takes the set of
    /// the default tests for each package. A program of the toolchain of a `[target]` entry takes only its own
    /// features, as a build of the program alone does, so no other package changes its bytes.
    async fn seed(&mut self, cx: &mut Cx<'_>, node: usize) -> Result<(), Failure> {
        self.nodes[node].seeded = true;
        let package = self.nodes[node].package;
        let context = self.context(self.nodes[node].target);
        if context != 0 && (cx.get::<Load>(&self.root).await?).apart(self.nodes[node].domain, context) {
            return Ok(());
        }
        let Some(floor) = &mut self.floor else {
            return Ok(());
        };
        let name = cx.names().read().text(self.pkgs[package].package.name).to_owned();
        if self.pkgs[package].domain.is_some() || !self.fixtures && self.exempt.contains(&name) {
            return Ok(());
        }
        let dev = self.nodes[node].dev || self.fixtures;
        let scope = (self.nodes[node].domain, dev, self.fixtures);
        let floor = match floor.entry(scope) {
            hash_map::Entry::Occupied(floor) => floor.into_mut(),
            hash_map::Entry::Vacant(floor) => {
                let requested = &self.facts[Target::REQUESTED.facts].1;
                let key = (self.root.clone(), scope, requested.target.clone());
                let sets = cx.get::<DomainFeatures>(&key).await?;
                let mut at = FastMap::default();
                // The first set of a key seeds its node.
                for (index, set) in sets.sets.iter().enumerate() {
                    at.entry((set.dir, set.place, set.role, set.triple, set.given.clone()))
                        .or_insert(index);
                }
                floor.insert(Floor { sets, at })
            }
        };
        let (dir, place, role) = (
            self.pkgs[package].dir,
            self.pkgs[package].place,
            self.nodes[node].target.role,
        );
        let triple = cx.intern(&self.facts[self.nodes[node].target.facts].1.target)?;
        let given = self.given[self.nodes[node].target.given].clone();
        let Some(&at) = floor.at.get(&(dir, place, role, triple, given)) else {
            return Ok(());
        };
        let sets = floor.sets.clone();
        let set = &sets.sets[at];
        for &(feature, cause) in &set.features {
            let cause = match cause {
                Cause::Entry { from, dep, .. } => Cause::Domain { from, dep },
                cause => cause,
            };
            self.enable(node, feature, cause);
        }
        for &cfg in &set.cfg {
            self.cfg(node, cfg);
        }
        Ok(())
    }

    fn queue(&mut self, node: usize) {
        if !self.nodes[node].queued {
            self.nodes[node].queued = true;
            self.queue.push(node);
        }
    }

    fn error(&mut self, code: &'static str, message: String) {
        self.report(Diagnostic::error(code, message));
    }

    /// Records `error`, or adds its notes to a known error with its message: so one SR6016 names each edge of a lock
    /// that broke.
    fn report(&mut self, error: Diagnostic) {
        let Some(known) = self.errors.iter_mut().find(|known| known.message == error.message) else {
            self.errors.push(error);
            return;
        };
        for note in &error.notes {
            if !known.notes.contains(note) {
                known.notes.push(note.clone());
            }
        }
    }

    /// Records that the lock of `domain` is broken, as `note` says.
    fn broken(&mut self, domain: usize, note: String) {
        self.report(resolve::unsolved(&self.files[domain], vec![note]));
    }

    /// The name and the version of `package`, as an error names it.
    fn label(&self, package: usize) -> String {
        let package = &self.pkgs[package].package;
        let name = self.names.read().text(package.name).to_owned();
        match package.version.as_deref() {
            Some(version) => format!("{name} {version}"),
            None => name,
        }
    }

    /// Checks manifest contradictions for `package`, which an edge of `node` binds.
    /// No member or previously checked domain package may share its `links` value. A tree must need no newer
    /// Rust than the build toolchain, or than the compiler of an MSRV context. SR4020 for a tree that needs a newer one
    /// than the toolchain of a `[target]` entry: that toolchain does not bound the lock.
    fn check(&mut self, outline: &Outline, node: usize, package: usize) {
        let (domain, context) = (self.nodes[node].domain, self.context(self.nodes[node].target));
        let pkg = &self.pkgs[package];
        let (links, rust_version) = (pkg.package.links, pkg.package.rust_version.as_deref());
        let needs = matches!(pkg.place, Place::Store { .. } | Place::Git { .. })
            .then(|| rust_version.and_then(resolve::release))
            .flatten();
        let toolchain = (self.compiler_of(context).selection.release())
            .map(|release| Version::new(release.major, release.minor, release.patch))
            .or_else(|| self.bound(context).cloned());
        if let (Some(needs), Some(toolchain)) = (needs, toolchain)
            && needs > toolchain
        {
            let label = self.label(package);
            if outline.apart(domain, context) {
                let message = format!(
                    "`{label}` needs Rust {needs}, and {} compiles it",
                    self.compiler_of(context).label()
                );
                let name = self.names.read().text(self.pkgs[package].package.name).to_owned();
                self.report(Diagnostic::error("SR4020", message).help(format!(
                    "take a version for rustc {toolchain} with `sr update {name} --precise <version>`, or name a newer \
                     toolchain"
                )));
            } else {
                self.broken(
                    domain,
                    format!("`{label}` needs Rust {needs}, and the build toolchain is {toolchain}"),
                );
            }
        }
        let Some(links) = links else {
            return;
        };
        let member = (0..self.pkgs.len())
            .find(|&other| self.pkgs[other].domain == Some(domain) && self.pkgs[other].package.links == Some(links));
        let other = *self.linked.entry((domain, links)).or_insert(package);
        for other in member.into_iter().chain((other != package).then_some(other)) {
            let value = self.names.read().text(links).to_owned();
            let note = format!(
                "`{}` and `{}` have `links = \"{value}\"`",
                self.label(package),
                self.label(other)
            );
            self.broken(domain, note);
        }
    }

    /// SR4020 when `package`, a member or a path package that an MSRV context reaches in `context`, states a
    /// `rust-version` above the compiler of the context. Its users would build it with that compiler.
    fn minimum(&mut self, context: usize, package: usize) {
        let pkg = &self.pkgs[package];
        let needs = (pkg.package.rust_version.as_deref())
            .filter(|_| matches!(pkg.place, Place::Member | Place::Path))
            .and_then(resolve::release);
        let (Some(bound), Some(needs)) = (self.bound(context), needs) else {
            return;
        };
        if needs > *bound {
            let message = format!(
                "`{}` needs Rust {needs}, and the context checks with rustc {bound}",
                self.label(package)
            );
            let help = "raise the `rust-version` of the context, or lower that of the package";
            self.report(Diagnostic::error("SR4020", message).help(help));
        }
    }

    /// The features of the root `node` that its request enables, and each feature of its package that they enable in
    /// turn. A root takes the features of its request before any edge reaches it.
    fn requested(&self, node: usize) -> Vec<Sym> {
        let pkg = &self.pkgs[self.nodes[node].package];
        let mut found: Vec<Sym> = (self.nodes[node].features.iter())
            .filter(|(_, cause)| matches!(cause, Cause::Request))
            .map(|&(feature, _)| feature)
            .collect();
        let mut at = 0;
        while let Some(&feature) = found.get(at) {
            at += 1;
            let entries = pkg.features.iter().find(|&&(name, _)| name == feature);
            for entry in entries.into_iter().flat_map(|(_, entries)| entries) {
                if let Entry::Feature(name) = *entry
                    && !found.contains(&name)
                {
                    found.push(name);
                }
            }
        }
        found
    }

    /// Enables `feature` in `node`. A request cause replaces a domain cause. `default` that the package does not
    /// declare enables nothing.
    fn enable(&mut self, node: usize, feature: Sym, cause: Cause) {
        let pkg = &self.pkgs[self.nodes[node].package];
        if !pkg.features.iter().any(|&(name, _)| name == feature) {
            if feature != self.default {
                let names = self.names.read();
                let (package, feature) = (names.text(pkg.package.name), names.text(feature));
                let message = format!("`{package}` has no feature `{feature}`");
                drop(names);
                self.error("SR4003", message);
            }
            return;
        }
        let features = &mut self.nodes[node].features;
        match features.iter_mut().find(|(name, _)| *name == feature) {
            Some((_, known @ Cause::Domain { .. })) => *known = cause,
            Some(_) => {}
            None => {
                features.push((feature, cause));
                self.queue(node);
            }
        }
    }

    fn cfg(&mut self, node: usize, cfg: Sym) {
        if !self.nodes[node].cfg.contains(&cfg) {
            self.nodes[node].cfg.push(cfg);
            self.queue(node);
        }
    }

    /// Builds `krate` in `node`, or waits until its package enables each feature that its `requires` names.
    fn activate(&mut self, node: usize, krate: (usize, bool)) {
        let state = &self.nodes[node];
        if state.crates.contains(&krate) || state.waiting.contains(&krate) {
            return;
        }
        if self.ready(node, krate.0) {
            self.nodes[node].crates.push(krate);
        } else {
            self.nodes[node].waiting.push(krate);
        }
        self.queue(node);
    }

    /// Whether `node` enables each feature that the `requires` of `krate` names.
    fn ready(&self, node: usize, krate: usize) -> bool {
        let requires = &self.pkgs[self.nodes[node].package].package.crates[krate].requires;
        let names = self.names.read();
        requires.iter().all(|&feature| self.enabled(&names, node, feature))
    }

    /// Whether `node` enables `feature`, which a `requires` names. `x/f` is the feature `f` of the dependency `x`, from any
    /// cause, as in Cargo.
    fn enabled(&self, names: &Interner, node: usize, feature: Sym) -> bool {
        let state = &self.nodes[node];
        let Some((dep, wanted)) = names.text(feature).split_once('/') else {
            return state.features.iter().any(|&(name, _)| name == feature);
        };
        let has = |to: usize| (self.nodes[to].features.iter()).any(|&(name, _)| names.text(name) == wanted);
        (state.linked.iter()).any(|&(name, to)| names.text(name) == dep && has(to))
    }

    /// The next queued node. With none, a node whose crate waits for a feature that its dependency has now.
    fn next(&mut self) -> Option<usize> {
        if let Some(node) = self.queue.pop() {
            return Some(node);
        }
        (0..self.nodes.len()).find(|&node| {
            self.nodes[node]
                .waiting
                .iter()
                .any(|&(krate, _)| self.ready(node, krate))
        })
    }

    /// Runs each queued node to its fixed point.
    async fn drain(&mut self, cx: &mut Cx<'_>) -> Result<(), Failure> {
        while let Some(node) = self.next() {
            self.nodes[node].queued = false;
            // A domain that fails to derive leaves its errors with those of the request. A first walk seeds no node.
            if !self.nodes[node].seeded
                && !self.facts.is_empty()
                && let Err(errors) = self.seed(cx, node).await
            {
                errors.into_iter().for_each(|error| self.report(error));
            }
            // A change to the node while it settles queues it again.
            self.settle(cx, node).await?;
            cx.cooperate().await;
        }
        Ok(())
    }

    /// Settles the graph in rounds of new locked edges. Each round downloads its missing trees together.
    /// Only the edges of an arriving tree bind again. The nodes resume in discovery order, so download order
    /// cannot change a feature cause or a unit index.
    async fn fetch<'e>(&mut self, cx: &mut Cx<'e>, mut trees: Option<&mut Trees<'e>>) -> Result<(), Failure> {
        self.fetches = trees.as_deref().map(Trees::names).unwrap_or_default();
        loop {
            self.drain(cx).await?;
            let mut pending = std::mem::take(&mut self.pending);
            if pending.is_empty() {
                return Ok(());
            }
            pending.sort_unstable();
            pending.dedup();
            for &(node, dep) in &pending {
                let key = (self.nodes[node].package, self.nodes[node].domain, dep);
                if !self.bound.contains_key(&key) {
                    let target = self.bind(cx, node, dep, trees.is_some()).await?;
                    self.bound.insert(key, target);
                }
            }
            let mut arrived = Vec::new();
            if let Some(trees) = trees.as_deref_mut() {
                for tree in self.missing.drain(..) {
                    trees.want(tree);
                }
                for (dir, url, revision) in self.missing_git.drain(..) {
                    trees.want_git(dir, &url, revision);
                }
                while let Some((dir, outcome)) = trees.next().await {
                    arrived.extend(trees.beside(self.arrived(cx, &dir, outcome.err())).await?);
                }
            }
            arrived.sort_unstable();
            for (node, dep) in arrived {
                let target = self.bind(cx, node, dep, false).await?;
                let state = &self.nodes[node];
                self.bound.insert((state.package, state.domain, dep), target);
            }
            for (node, dep) in pending {
                let state = &self.nodes[node];
                let Some(target) = self.bound[&(state.package, state.domain, dep)] else {
                    continue;
                };
                let package = self.pkgs[state.package].package.clone();
                if self.pkgs[target].place != Place::Member {
                    self.check(&*cx.get::<Load>(&self.root).await?, node, target);
                }
                for platform in self.targets(node, &package.deps[dep]).into_iter().flatten() {
                    self.follow(cx, node, dep, platform).await?;
                }
            }
        }
    }

    /// Renews the manifest of each waiting package in a published tree and returns its waiting edges.
    async fn arrived(
        &mut self,
        cx: &mut Cx<'_>,
        dir: &str,
        failed: Option<Diagnostic>,
    ) -> Result<Vec<PendingEdge>, Failure> {
        let mut waiting = self.waiting.remove(dir).unwrap_or_default();
        if let Some(error) = failed {
            self.report(error);
            return Ok(Vec::new());
        }
        if let Some(store) = cx.store().map(Path::to_path_buf) {
            waiting.sort_unstable();
            for packages in waiting.chunk_by(|a, b| a.0 == b.0) {
                cx.renew::<FileDigest>(&store.join(&packages[0].0).join("Cargo.toml"))
                    .await?;
            }
        }
        Ok(waiting.into_iter().map(|(_, edge)| edge).collect())
    }

    /// Walk errors after the fixed point. Includes each recorded error and each artifact whose crate waits for a
    /// feature that its package does not enable.
    fn finish(&mut self) -> Result<(), Failure> {
        for node in 0..self.nodes.len() {
            for at in 0..self.nodes[node].files.len() {
                let file = self.nodes[node].files[at];
                if !self.ready(file.node, file.krate) {
                    let pkg = &self.pkgs[self.nodes[file.node].package];
                    let names = self.names.read();
                    let krate = &pkg.package.crates[file.krate];
                    let missing: Vec<&str> = krate
                        .requires
                        .iter()
                        .filter(|&&feature| !self.enabled(&names, file.node, feature))
                        .map(|feature| names.text(*feature))
                        .collect();
                    let message = format!(
                        "artifact `{}` requires features: {}",
                        names.text(krate.name),
                        missing.join(", ")
                    );
                    drop(names);
                    self.error("SR1006", message);
                }
            }
        }
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(std::mem::take(&mut self.errors))
        }
    }

    /// Applies what `node` holds: its feature entries, its waiting crates, the library and build script of its
    /// package, and each edge of its crates.
    async fn settle(&mut self, cx: &mut Cx<'_>, node: usize) -> Result<(), Failure> {
        let pkg = self.nodes[node].package;
        while self.nodes[node].expanded < self.nodes[node].features.len() {
            let (feature, _) = self.nodes[node].features[self.nodes[node].expanded];
            self.nodes[node].expanded += 1;
            let Some(declared) = self.pkgs[pkg].features.iter().position(|&(name, _)| name == feature) else {
                continue;
            };
            for at in 0..self.pkgs[pkg].features[declared].1.len() {
                let entry = self.pkgs[pkg].features[declared].1[at];
                // Each feature applies its entries once.
                match entry {
                    Entry::Dep(dep) => self.nodes[node].optional.push(dep),
                    Entry::Weak(dep, name) => self.nodes[node].weak.push((dep, name, Some(feature))),
                    Entry::Implied(dep) => self.nodes[node].implied.push((dep, feature)),
                    Entry::Feature(name) => self.enable(node, name, Cause::Feature(feature)),
                }
            }
        }
        let waiting = std::mem::take(&mut self.nodes[node].waiting);
        for krate in waiting {
            if self.ready(node, krate.0) {
                self.nodes[node].crates.push(krate);
            } else {
                self.nodes[node].waiting.push(krate);
            }
        }
        let package = self.pkgs[pkg].package.clone();
        for index in 0..self.nodes[node].crates.len() {
            let (krate, _) = self.nodes[node].crates[index];
            let kind = package.crates[krate].kind;
            let links = kind == CrateKind::Bin || kind.dev();
            // A target crate loads the proc-macro library of its package from the host.
            if let Some(lib) = self.pkgs[pkg].lib.filter(|&lib| links && lib != krate) {
                let key = self.reach(pkg, self.nodes[node].target, &self.nodes[node]);
                let to = self.node(key);
                self.activate(to, (lib, false));
            }
            if let Some(build) = self.pkgs[pkg].build.filter(|&build| build != krate) {
                self.activate(node, (build, false));
            }
            // An integration test or bench runs the binaries of its package, as in Cargo.
            if matches!(kind, CrateKind::Test | CrateKind::Bench) {
                for (bin, krate) in package.crates.iter().enumerate() {
                    if krate.kind == CrateKind::Bin {
                        self.activate(node, (bin, false));
                    }
                }
            }
        }
        for (index, dep) in package.deps.iter().enumerate() {
            for target in self.targets(node, dep).into_iter().flatten() {
                self.follow(cx, node, index, target).await?;
            }
        }
        Ok(())
    }

    /// The targets on which `dep` contributes features. A selected member also contributes its test dependencies
    /// when its library builds for a procedural macro. Only a test root links those dependencies.
    fn targets(&self, node: usize, dep: &Dep) -> [Option<Target>; 2] {
        let state = &self.nodes[node];
        let pkg = &self.pkgs[state.package];
        let test_features = state.dev && pkg.selected && dep.class == DepClass::Test && dep.krate.is_none();
        let mut targets = [None; 2];
        // A crate that waits for a feature of `dep` needs the features of `dep` before it builds.
        let waits = |&&(krate, _): &&(usize, bool)| {
            let (names, crates) = (self.names.read(), &pkg.package.crates);
            let of = |&feature: &Sym| {
                names
                    .text(feature)
                    .split_once('/')
                    .is_some_and(|(x, _)| x == names.text(dep.name))
            };
            crates[krate].requires.iter().any(of)
        };
        for &(krate, harness) in state.crates.iter().chain(state.waiting.iter().filter(waits)) {
            let kind = pkg.package.crates[krate].kind;
            let target = state.target.for_crate(kind);
            if targets[target.role as usize].is_none()
                && (serves(dep, krate, kind, harness) || (test_features && kind != CrateKind::Build))
                && self.applies(node, dep, target)
            {
                targets[target.role as usize] = Some(target);
            }
        }
        targets
    }

    /// Whether `dep` applies to a `target` crate in `node`. An optional dependency needs `dep:`. Its condition must
    /// hold on target facts with each cfg that the node compiles with ([`Walk::passed`]), as `rustc --print cfg`
    /// gives them to Cargo. A first walk, with no facts, follows no condition.
    fn applies(&self, node: usize, dep: &Dep, target: Target) -> bool {
        let state = &self.nodes[node];
        let spec = dep.spec();
        if spec.optional && !state.optional.contains(&dep.name) {
            return false;
        }
        spec.condition().is_none_or(|when| {
            let names = self.names.read();
            (self.facts.get(target.facts)).is_some_and(|(_, facts)| {
                facts.holds(when, &|name, value| {
                    self.passed(node, (target, facts), &names, (name, value))
                })
            })
        })
    }

    /// Whether each crate of `node` for `target`, whose facts are `facts`, compiles with the custom cfg `cfg`: a
    /// dependent passes it, it is a legacy `--cfg` of an entry of `[target]` whose condition holds, or, on the target
    /// role, it is one of the profile or `fuzzing` of a profile based on `fuzz`.
    fn passed(
        &self,
        node: usize,
        (target, facts): (Target, &Facts),
        names: &Interner,
        cfg: (&str, Option<&str>),
    ) -> bool {
        let requested = || self.compilers[&self.facts[target.facts].0].profile.is_none();
        (self.fuzzing && target.role == Role::Target && cfg == ("fuzzing", None) && requested())
            || (self.nodes[node].cfg.iter().chain(self.given(target)))
                .any(|&passed| setting(names.text(passed)) == Some(cfg))
            || (self.global.iter()).any(|(condition, cfgs)| {
                cfgs.iter().any(|passed| setting(passed) == Some(cfg)) && facts.holds(condition, &|_, _| false)
            })
    }

    /// Follows the dependency `index` of `node` for a crate of `target`: enables the target with what the entry
    /// requests.
    async fn follow(&mut self, cx: &mut Cx<'_>, node: usize, index: usize, platform: Target) -> Result<(), Failure> {
        let package = self.pkgs[self.nodes[node].package].package.clone();
        let dep = &package.deps[index];
        let own = match dep.target {
            DepTarget::Crate(krate) => Some(krate),
            _ => None,
        };
        let target = match &dep.target {
            DepTarget::Crate(_) => self.nodes[node].package,
            DepTarget::Member(name) => self.members[name],
            DepTarget::External(requirement) => {
                let key = (self.nodes[node].package, self.nodes[node].domain, index);
                if let Some(target) = self.bound.get(&key) {
                    let Some(target) = *target else { return Ok(()) };
                    target
                } else if let Source::Path(path) = &requirement.source
                    && !matches!(self.pkgs[key.0].place, Place::Git { .. })
                {
                    let target = self.external(cx, path, key.1).await?;
                    self.bound.insert(key, Some(target));
                    target
                } else {
                    self.pending.push((node, index));
                    return Ok(());
                }
            }
        };
        let domain = self.pkgs[target].domain.unwrap_or(self.nodes[node].domain);
        let spec = dep.spec();
        // A crate and the libraries of its domain take one compiler. A library of another domain takes that of its own.
        let from = self.context(platform);
        let context = match domain == self.nodes[node].domain || self.facts.is_empty() {
            true => from,
            false => {
                let outline = cx.get::<Load>(&self.root).await?;
                let triple = &self.facts[platform.facts].1.target;
                match platform.role {
                    Role::Host => domain,
                    _ => outline.context(domain, triple),
                }
            }
        };
        if spec.links() {
            self.compiler(cx, context).await?;
            self.minimum(context, target);
        }
        // External packages declare their `cfg` lists in manifests or build scripts. Runs check build-script
        // declarations.
        if matches!(dep.target, DepTarget::External(_)) && self.pkgs[target].build.is_none() {
            let names = cx.names().read();
            let owner = &self.pkgs[target].package;
            let found: Vec<String> = (dep.spec().cfg.iter())
                .filter_map(|&name| undeclared(names.text(owner.name), &owner.cfgs, names.text(name), &names))
                .collect();
            drop(names);
            for message in found {
                self.error("SR1014", message);
            }
        }
        let mut destinations = [None; 3];
        // The node of the target build that a proc macro of the request gives features to, and the features of its
        // request.
        let mut mirrored: Option<(usize, Vec<Sym>)> = None;
        if spec.links() {
            let library = self.pkgs[target].linked(own);
            let Some(lib) = library else {
                let message = format!("`{}` has no library to link", cx.names().read().text(dep.name));
                self.error("SR4003", message);
                return Ok(());
            };
            let macro_lib = self.pkgs[target].package.crates[lib].kind == CrateKind::ProcMacro;
            let platform = if macro_lib { platform.host() } else { platform };
            if self.compiler_of(context).identity != self.compiler_of(from).identity {
                self.apart(node, dep.name, (from, context));
                return Ok(());
            }
            let from = &self.nodes[node];
            let dev = from.dev;
            // Cargo also resolves a proc macro of the request for the target, with the features of the request alone,
            // so the features that those ask of a member reach the target build of that member too. A feature that
            // an edge of another package enables stays on the host.
            let mirror = from.root
                && self.pkgs[from.package].host()
                && platform.role == Role::Host
                && !macro_lib
                && dep.class != DepClass::Build
                && matches!(dep.target, DepTarget::Member(_));
            let enables = if mirror { self.requested(node) } else { Vec::new() };
            let asks =
                |entry: &Entry<Sym>| matches!(*entry, Entry::Dep(name) | Entry::Implied(name) if name == dep.name);
            let enabled = !spec.optional
                || (self.pkgs[from.package].features.iter())
                    .any(|(name, entries)| enables.contains(name) && entries.iter().any(asks));
            let to = self.node((target, platform, dev, domain));
            self.activate(to, (lib, false));
            destinations[0] = Some(to);
            if !self.nodes[node].linked.contains(&(dep.name, to)) {
                self.nodes[node].linked.push((dep.name, to));
            }
            if mirror && enabled {
                let requested = self.on(cx, domain, self.requested).await?;
                destinations[2] = Some(self.node((target, requested, dev, domain)));
            }
            mirrored = destinations[2].map(|mirror| (mirror, enables));
        }
        if let Some(artifact) = &spec.artifact
            && !self.facts.is_empty()
        {
            let to = self.files(cx, node, index, target, platform, artifact).await?;
            if destinations[0] != to {
                destinations[1] = to;
            }
        }
        for to in destinations.iter().copied().flatten() {
            for &cfg in &spec.cfg {
                self.cfg(to, cfg);
            }
            let cause = |by| Cause::Entry {
                from: package.name,
                dep: dep.name,
                by,
            };
            // A file of this package inherits its features unless the entry turns off defaults. A test reads the
            // file of the build request, without the extra features of its test dependencies.
            if own.is_some() {
                let file = destinations[1] == Some(to);
                if !file || spec.default_features {
                    let built = file && self.nodes[node].root && self.nodes[node].dev;
                    for at in 0..self.nodes[node].features.len() {
                        let (feature, cause) = self.nodes[node].features[at];
                        if !built || cause == Cause::Request {
                            self.enable(to, feature, cause);
                        }
                    }
                }
                for at in 0..self.nodes[node].cfg.len() {
                    let cfg = self.nodes[node].cfg[at];
                    self.cfg(to, cfg);
                }
            }
            for &feature in &spec.features {
                self.enable(to, feature, cause(None));
            }
            if own.is_none() && spec.default_features {
                self.enable(to, self.default, cause(None));
            }
            let weak: Vec<_> = self.nodes[node]
                .weak
                .iter()
                .filter(|&&(name, _, by)| {
                    name == dep.name
                        && (mirrored.as_ref()).is_none_or(|(mirror, requested)| {
                            *mirror != to || by.is_none_or(|feature| requested.contains(&feature))
                        })
                })
                .map(|&(_, feature, by)| (feature, by))
                .collect();
            for (feature, by) in weak {
                self.enable(to, feature, by.map_or(Cause::Request, |by| cause(Some(by))));
            }
            let implied: Vec<Sym> = self.nodes[node]
                .implied
                .iter()
                .filter(|&&(name, _)| name == dep.name)
                .map(|&(_, by)| by)
                .collect();
            for by in implied {
                self.enable(node, dep.name, Cause::Feature(by));
            }
        }
        Ok(())
    }

    /// SR4033 for the library `dep`, which a crate of `node` links. The compiler of the context `from` builds the
    /// crate, and that of `to` the library.
    fn apart(&mut self, node: usize, dep: Sym, (from, to): (usize, usize)) {
        let (package, name) = (
            self.label(self.nodes[node].package),
            self.names.read().text(dep).to_owned(),
        );
        let message = format!("`{package}` links `{name}`, which another compiler builds");
        let error = Diagnostic::error("SR4033", message)
            .note(format!(
                "`{package}` builds with {}, and `{name}` with {}",
                self.compiler_of(from).label(),
                self.compiler_of(to).label()
            ))
            .help(format!(
                "take a file of `{name}`, such as `artifact = \"bin\"`. Or give the domain of `{package}` a `root` and name \
                 `{name}` by its `path`, so that the domain builds a copy of its own from the `Cargo.toml` of `{name}`"
            ));
        self.report(error);
    }

    /// Selects artifact crates and records their edges in the context that the entry names, for the compiler of the
    /// package that gives them. None for a file of another compiler in the walk of the sets of a domain: the sets need
    /// no such file, and it would install that compiler. None too for a file that the plan leaves out ([`Walk::leaves`]).
    async fn files(
        &mut self,
        cx: &mut Cx<'_>,
        node: usize,
        dep: usize,
        package: usize,
        consumer: Target,
        artifact: &Artifacts,
    ) -> Result<Option<usize>, Failure> {
        let pkg = &self.pkgs[package];
        let entry = &self.pkgs[self.nodes[node].package].package.deps[dep];
        let build = entry.class == DepClass::Build;
        let own = match entry.target {
            DepTarget::Crate(krate) => Some(pkg.package.crates[krate].name),
            _ => None,
        };
        let given = entry.spec().cfg.clone();
        let selected = self.select(package, own, artifact)?;
        let member = pkg.domain;
        let domain = member.unwrap_or(self.nodes[node].domain);
        let outline = cx.get::<Load>(&self.root).await?;
        let name = artifact.target.map(|name| cx.names().read().text(name).to_owned());
        let like = match name.as_deref() {
            // A member takes the target of its domain, also when a build script reads it.
            None if member.is_some_and(|domain| outline.domains[domain].target.is_some()) => self.requested,
            Some("host") => consumer.host(),
            // `target`, of a `Cargo.toml` or an index line, names the target of the build for a build dependency.
            Some("target") if build => self.requested,
            None | Some("target") => consumer,
            Some(_) => self.requested,
        };
        let (context, triple) = match name.filter(|name| !matches!(name.as_str(), "host" | "target")) {
            Some(triple) => (outline.context(domain, &triple), triple),
            None => self.machine(&outline, domain, like),
        };
        if self.within.is_some_and(|within| outline.apart(within, context)) || self.leaves(cx, context).await? {
            return Ok(None);
        }
        let target = self.at(cx, domain, (context, like.role, triple)).await?;
        self.minimum(context, package);
        let given = distinct(&mut self.given, given).index();
        // No test dependency adds a feature to a file, so a test reads the file that a build makes.
        let to = self.node((package, Target { given, ..target }, false, domain));
        for krate in selected {
            self.activate(to, (krate, false));
            let file = File {
                dep,
                target: consumer,
                node: to,
                krate,
            };
            if !self.nodes[node].files.contains(&file) {
                self.nodes[node].files.push(file);
            }
        }
        Ok(Some(to))
    }

    /// Resolves each artifact selector to declared crates. Names and kinds never fall back to another crate.
    fn select(&self, package: usize, own: Option<Sym>, artifact: &Artifacts) -> Result<Vec<usize>, Failure> {
        let pkg = &self.pkgs[package].package;
        let names = self.names.read();
        let mut selected = Vec::new();
        for &(kind, name) in &artifact.kinds {
            let named = |krate: &Crate| krate.kind == kind && name.is_none_or(|name| name == krate.name);
            let candidates: Vec<usize> = (pkg.crates.iter().enumerate())
                .filter(|(_, krate)| named(krate) && own.is_none_or(|own| own == krate.name))
                .map(|(index, _)| index)
                .collect();
            let selector = name.map_or_else(
                || kind.as_str().to_owned(),
                |name| format!("{}:{}", kind.as_str(), names.text(name)),
            );
            if candidates.is_empty() {
                let owner = names.text(own.unwrap_or(pkg.name));
                let mut error = Diagnostic::error("SR1006", format!("`{owner}` has no `{selector}` artifact"));
                // An entry on the own package takes the crate that it names, and the selector names another one.
                if let Some(krate) = pkg.crates.iter().find(|krate| named(krate)) {
                    let entry = format!("{} = {{ artifact = \"{}\" }}", names.text(krate.name), kind.as_str());
                    error = error.help(format!("name the crate: `{entry}`"));
                }
                return Err(vec![error]);
            }
            if kind != CrateKind::Bin && candidates.len() != 1 {
                let choices: Vec<String> = candidates
                    .iter()
                    .map(|&index| format!("{}:{}", kind.as_str(), names.text(pkg.crates[index].name)))
                    .collect();
                let message = format!("`{}` has more than one `{selector}` artifact", names.text(pkg.name));
                return Err(vec![
                    Diagnostic::error("SR1006", message).help(format!("select one: {}", choices.join(", "))),
                ]);
            }
            for krate in candidates {
                if !selected.contains(&krate) {
                    selected.push(krate);
                }
            }
        }
        Ok(selected)
    }

    /// The package bound by edge `index` of `node` in its domain solution. A
    /// root `[patch]` member, path package, or tree package. `None` once it records the error of an edge that binds
    /// no record, or of a source that the store does not hold.
    async fn bind(
        &mut self,
        cx: &mut Cx<'_>,
        node: usize,
        index: usize,
        acquire: bool,
    ) -> Result<Option<usize>, Failure> {
        let domain = self.nodes[node].domain;
        if !self.solved.contains_key(&domain) {
            let key = (self.root.clone(), domain);
            let lock = cx.get::<resolve::Replayed>(&key).await?;
            let request = cx.get::<resolve::Request>(&key).await?;
            let solved = match self.bound(domain) {
                None => Solved::new(lock, request),
                Some(bound) => match Solved::minimum(lock, request, (&self.files[domain], bound)) {
                    Ok(solved) => solved,
                    Err(error) => {
                        self.report(error);
                        return Ok(None);
                    }
                },
            };
            self.solved.insert(domain, solved);
        }
        // A named solution binds only the members that its bound reaches. A lock that binds no member that
        // the walk reaches is not current for it.
        let pkg = &self.pkgs[self.nodes[node].package];
        if pkg.place == Place::Member
            && let Some(bound) = self.bound(domain)
        {
            let name = self.names.read().text(pkg.package.name).to_owned();
            if self.solved[&domain].member(&name).is_none() {
                let file = &self.files[domain];
                let message =
                    format!("`rust-version` {bound} does not hold: `{file}` solves no requirement of `{name}` with it");
                let error = Diagnostic::error("SR6014", message).help("run `sr update`, which solves each bound again");
                self.report(error);
                return Ok(None);
            }
        }
        let (next, wants, to) = {
            let pkg = &self.pkgs[self.nodes[node].package];
            let dep = &pkg.package.deps[index];
            let solved = &self.solved[&domain];
            let names = self.names.read();
            let identity;
            let owner = match pkg.place {
                Place::Member => Owner::Member(names.text(pkg.package.name)),
                Place::Path | Place::Store { .. } | Place::Git { .. } => {
                    identity = pkg.identity(&names);
                    Owner::Record(&identity)
                }
            };
            // The package and the requirement, which a rename of the edge does not change.
            let (wanted, requirement) = match &dep.target {
                DepTarget::External(written) => (written.name, written.version.as_ref()),
                DepTarget::Crate(_) | DepTarget::Member(_) => (dep.name, None),
            };
            let next = match solved.bind(owner, dep, &names) {
                Bound::Member => self.members.get(&wanted).map(|&member| Next::Member(member)),
                Bound::Record(_, Source::Path(dir)) => Some(Next::Path(dir)),
                Bound::Record(record, Source::Registry(registry)) => {
                    (record.checksum).map(|checksum| Next::Tree(registry, record.version.clone(), checksum))
                }
                Bound::Record(record, source @ Source::Git { .. }) => (record.revision.clone())
                    .map(|revision| Next::Git(source, revision, record.dir.clone(), record.identity.clone())),
                Bound::Broken => None,
            };
            let to = names.text(wanted).to_owned();
            let wants = requirement.map_or_else(|| to.clone(), |requirement| format!("{to} {requirement}"));
            (next, wants, to)
        };
        let waiting = acquire.then_some((node, index));
        let target = match next {
            Some(Next::Member(member)) => return Ok(Some(member)),
            Some(Next::Path(dir)) => self.external(cx, &dir, domain).await?,
            Some(Next::Tree(registry, version, checksum)) => {
                match self.tree(cx, waiting, &registry, &to, (&version, &checksum)).await? {
                    Some(package) => package,
                    None => return Ok(None),
                }
            }
            Some(Next::Git(source, revision, dir, record)) => {
                match self
                    .git_tree(cx, waiting, &source, (&revision, dir.as_deref()), &record)
                    .await?
                {
                    Some(package) => package,
                    None => return Ok(None),
                }
            }
            None => {
                let file = &self.files[domain];
                let from = self.label(self.nodes[node].package);
                let note = format!("`{from}` requires `{wants}`, and `{file}` binds no record of `{to}` that it takes");
                self.broken(domain, note);
                return Ok(None);
            }
        };
        Ok(Some(target))
    }

    /// The package of the tree of `name` `version` from `registry` whose archive has `checksum`, once for each tree, which
    /// an edge binds. A missing tree queues `edge` for download or records SR4001.
    async fn tree(
        &mut self,
        cx: &mut Cx<'_>,
        edge: Option<PendingEdge>,
        registry: &str,
        name: &str,
        (version, checksum): (&Version, &crate::digest::Sha256),
    ) -> Result<Option<usize>, Failure> {
        let dir = crate::store::source_dir(name, version, checksum);
        let key = (cx.intern(&dir)?, cx.intern(self::registry(&self.registries, registry))?);
        if let Some(&package) = self.trees.get(&key) {
            return Ok(Some(package));
        }
        let package = match cx.get::<Acquired>(&dir).await {
            Ok(package) => package,
            Err(errors)
                if let Some(edge) = edge
                    && self.fetches.iter().any(|name| name == registry)
                    && errors.iter().all(|error| error.code == "SR4001") =>
            {
                let waiting = self.waiting.entry(dir.clone()).or_default();
                if waiting.is_empty() {
                    self.missing.push(Tree {
                        registry: registry.to_owned(),
                        dir: dir.clone(),
                        name: name.to_owned(),
                        version: version.clone(),
                        checksum: *checksum,
                    });
                }
                waiting.push((dir, edge));
                return Ok(None);
            }
            Err(errors) => {
                errors.into_iter().for_each(|error| self.report(error));
                return Ok(None);
            }
        };
        let place = Place::Store {
            registry: cx.intern(registry)?,
            identity: key.1,
        };
        self.pkgs.push(Pkg::new(cx, package, place, None)?);
        self.trees.insert(key, self.pkgs.len() - 1);
        Ok(Some(self.pkgs.len() - 1))
    }

    /// The package in `dir` of git `revision`'s tree from `source`, with lock record `record`. An edge
    /// binds it once per package. A missing tree queues `edge` for acquisition or records SR4001.
    async fn git_tree(
        &mut self,
        cx: &mut Cx<'_>,
        edge: Option<PendingEdge>,
        source: &Source,
        (revision, dir): (&str, Option<&str>),
        record: &str,
    ) -> Result<Option<usize>, Failure> {
        let tree = crate::store::git_dir(revision);
        let path = dir.map_or_else(|| tree.clone(), |dir| format!("{tree}/{dir}"));
        let key = (cx.intern(&path)?, cx.intern(record)?);
        if let Some(&package) = self.trees.get(&key) {
            return Ok(Some(package));
        }
        let Source::Git { url, reference } = source else {
            return Ok(None);
        };
        let package = match cx.get::<Acquired>(&path).await {
            Ok(package) => package,
            Err(errors)
                if let Some(edge) = edge
                    && errors.iter().all(|error| error.code == "SR4001") =>
            {
                let Some(parsed) = crate::vcs::Revision::parse(revision) else {
                    errors.into_iter().for_each(|error| self.report(error));
                    return Ok(None);
                };
                let waiting = self.waiting.entry(tree.clone()).or_default();
                if waiting.is_empty() {
                    self.missing_git.push((tree, url.clone(), parsed));
                }
                waiting.push((path, edge));
                return Ok(None);
            }
            Err(errors) => {
                errors.into_iter().for_each(|error| self.report(error));
                return Ok(None);
            }
        };
        let place = Place::Git {
            record: key.1,
            cargo: cx.intern(&crate::view::cargo::git_source(url, reference, Some(revision)))?,
        };
        self.pkgs.push(Pkg::new(cx, package, place, None)?);
        self.trees.insert(key, self.pkgs.len() - 1);
        Ok(Some(self.pkgs.len() - 1))
    }

    /// The dependency package at `path`, relative to the root.
    async fn external(&mut self, cx: &mut Cx<'_>, path: &str, domain: usize) -> Result<usize, Failure> {
        let workspace = |at: usize| if self.paths[at].is_some() { at } else { 0 };
        let scope = workspace(domain);
        if self.paths[scope].as_ref().is_none_or(FastMap::is_empty) {
            let names = cx.names().read();
            let mut paths = FastMap::default();
            for (index, pkg) in self.pkgs.iter().enumerate() {
                if pkg.domain.is_some_and(|of| workspace(of) == scope) {
                    paths.insert(names.text(pkg.dir).to_owned(), index);
                }
            }
            self.paths[scope] = Some(paths);
        }
        let paths = self.paths[scope].get_or_insert_default();
        if let Some(&package) = paths.get(path) {
            return Ok(package);
        }
        // The walk keeps the path as written too, which the inputs of a unit look up.
        let dir = inside(cx, &self.root.dir, path).await?;
        let index = match paths.get(&dir) {
            Some(&package) => package,
            None => {
                let key = (self.root.dir.clone(), PathBuf::from(&dir));
                let package = cx.get::<Dependency>(&key).await?;
                self.pkgs.push(Pkg::new(cx, package, Place::Path, None)?);
                self.pkgs.len() - 1
            }
        };
        paths.insert(dir, index);
        paths.insert(path.to_owned(), index);
        Ok(index)
    }

    /// The settings of each variant of `slots`: those of its class on its target in `settings`, then those of the table
    /// of each third-party package of its profile for such a package, then those of its own package. Each flag of a
    /// package interns before the names of the build are read.
    fn settings_of(
        &self,
        cx: &Cx<'_>,
        (targets, settings): (&[OnTarget], &[Id<Codegen>]),
        (slots, variants): (&[Slot], &[Variant]),
        codegen: &mut Vec<Codegen>,
    ) -> Result<Vec<Id<Codegen>>, Failure> {
        let third_party = cx.intern(THIRD_PARTY)?;
        let mut setting_of = Vec::with_capacity(variants.len());
        for &(slot, unwind) in variants {
            let (node, krate, harness) = slots[slot];
            let (state, pkg) = (&self.nodes[node], &self.pkgs[self.nodes[node].package]);
            let target = state.target.for_crate(pkg.package.crates[krate].kind);
            let first_party = self.first_party(pkg);
            let class = match (target.role, first_party) {
                // The test of a first-party proc macro is a program of the project on the host, so it takes the debug
                // information of the profile, as each other test does.
                (Role::Host, true) if harness => Class::FirstParty,
                (Role::Host, _) => Class::Host,
                (_, true) => Class::FirstParty,
                (_, false) => Class::Dependency,
            };
            let mut setting = settings[6 * target.facts + class as usize + 3 * usize::from(unwind)];
            let packages = &targets[target.facts].packages;
            let of = |name: Sym| packages.iter().filter(move |(held, _)| *held == name);
            let tables = of(third_party).filter(|_| !first_party).chain(of(pkg.package.name));
            let mut layers = tables.flat_map(|(_, layers)| layers).peekable();
            if layers.peek().is_some() {
                let mut settings = codegen[setting.index()].clone();
                for layer in layers {
                    settings.apply(cx.names(), layer).map_err(resource)?;
                }
                settings.split_debuginfo = self.facts[target.facts].1.split_debuginfo(settings.split_debuginfo);
                setting = distinct(codegen, settings);
            }
            setting_of.push(setting);
        }
        Ok(setting_of)
    }

    /// Gives a host library the `debug` and the `lto` of a target library of its crate whose other settings, features,
    /// and cfg are equal, also when their inputs differ, as Cargo resolves a deferred debuginfo
    /// ([`OnTarget::deferred`]). Cargo rejects `lto` in `build-override` and in a package table, so a host unit of Cargo
    /// keeps the `lto` of its profile. Each host unit compiles with no LTO in both tools ([`Lto::Object`]). The two
    /// libraries then share the run of their build script. The two have one triple, so a request that names the triple of
    /// the host defers too: Cargo with `--target` gives each host library the `debug` of its profile, which is the `debug`
    /// of that target library.
    fn defer_debug(
        &self,
        (slots, variants, triples): (&[Slot], &[Variant], &[Sym]),
        targets: &[OnTarget],
        codegen: &mut Vec<Codegen>,
        setting_of: &mut [Id<Codegen>],
    ) {
        // The crate, the compiler, the triple, the features, and the cfg of variant `index`, when it is a library of
        // `role`.
        let library = |index: usize, role: Role| {
            let (node, krate, harness) = slots[variants[index].0];
            let state = &self.nodes[node];
            let kind = self.pkgs[state.package].package.crates[krate].kind;
            let target = state.target.for_crate(kind);
            let deferred = targets[target.facts].deferred;
            (deferred && kind == CrateKind::Lib && !harness && target.role == role).then(|| {
                let mut features: Vec<Sym> = state.features.iter().map(|&(feature, _)| feature).collect();
                features.sort_unstable();
                let mut cfg = self.cfgs(state, target);
                cfg.sort_unstable();
                let place = (self.facts[target.facts].0, triples[target.facts]);
                (state.package, krate, place, features, cfg)
            })
        };
        let mut libraries: FastMap<_, Vec<Id<Codegen>>> = FastMap::default();
        for (index, &setting) in setting_of.iter().enumerate() {
            if let Some(key) = library(index, Role::Target) {
                libraries.entry(key).or_default().push(setting);
            }
        }
        for (index, setting) in setting_of.iter_mut().enumerate() {
            let Some(key) = library(index, Role::Host) else {
                continue;
            };
            let host = codegen[setting.index()].clone();
            let shared = (libraries.get(&key).into_iter().flatten())
                .map(|target| &codegen[target.index()])
                .find(|target| {
                    host == Codegen {
                        debug: host.debug,
                        lto: host.lto,
                        ..(*target).clone()
                    }
                })
                .map(|target| (target.debug, target.lto));
            if let Some((debug, lto)) = shared {
                *setting = distinct(codegen, Codegen { debug, lto, ..host });
            }
        }
    }

    /// The cfgs of a crate of `state` for `target`: those that its dependents pass, and those of its program and of the
    /// profile.
    fn cfgs(&self, state: &Node, target: Target) -> Vec<Sym> {
        let given = self.given(target).filter(|cfg| !state.cfg.contains(cfg));
        state.cfg.iter().chain(given).copied().collect()
    }

    /// The cfgs that each crate for `target` takes: those that an artifact entry gives its program, then those of the
    /// profile that the entry does not give. A host unit takes none of the profile.
    fn given(&self, target: Target) -> impl Iterator<Item = &Sym> {
        let given = &self.given[target.given];
        let profile = (self.compilers[&self.facts[target.facts].0].cfgs.iter())
            .filter(move |cfg| target.role == Role::Target && !given.contains(cfg));
        given.iter().chain(profile)
    }

    /// SR4015 for each package of a variant of `slots` that enables two features of one of its exclusive groups.
    fn conflicts(&self, names: &Interner, slots: &[Slot], variants: &[Variant]) -> Vec<Diagnostic> {
        let mut checked = FastSet::default();
        let mut conflicts = Vec::new();
        for &(slot, _) in variants {
            let node = slots[slot].0;
            let state = &self.nodes[node];
            let package = &self.pkgs[state.package].package;
            if package.feature_groups.is_empty() || !checked.insert(node) {
                continue;
            }
            let enabled: FastMap<_, _> = state.features.iter().copied().collect();
            for (group, members) in &package.feature_groups {
                let enabled: Vec<_> = members
                    .iter()
                    .filter_map(|feature| enabled.get(feature).map(|cause| (*feature, *cause)))
                    .collect();
                if enabled.len() < 2 {
                    continue;
                }
                let features: Vec<_> = enabled
                    .iter()
                    .map(|(feature, _)| format!("`{}`", names.text(*feature)))
                    .collect();
                let mut error = Diagnostic::error(
                    "SR4015",
                    format!(
                        "package `{}` enables mutually exclusive features in group `{}`: {}",
                        names.text(package.name),
                        names.text(*group),
                        features.join(", ")
                    ),
                );
                error = error.note(format!(
                    "{:?} context `{}`",
                    state.target.role, self.facts[state.target.facts].1.target
                ));
                for (feature, cause) in enabled {
                    error = error.note(format!("`{}`: {}", names.text(feature), cause.describe(names)));
                }
                conflicts.push(error.help("enable one feature from the group, or change the requested contexts"));
            }
        }
        conflicts
    }

    /// Keep the actual bindings into the cycle and their incoming paths. An earlier release on
    /// such a path can disable an optional edge without changing either endpoint of the cycle.
    async fn cycle(&self, cx: &mut Cx<'_>, nodes: &[usize]) -> Result<Option<(usize, resolve::Cycle)>, Failure> {
        let Some(&first) = nodes.first() else { return Ok(None) };
        let domain = self.nodes[first].domain;
        if nodes.iter().any(|&node| self.nodes[node].domain != domain) {
            return Ok(None);
        }
        let mut cycle = resolve::Cycle::default();
        let pending = nodes.iter().map(|&node| self.nodes[node].package).collect();
        let Some(affected) = self.conditions(domain, pending, &mut cycle) else {
            return Ok(None);
        };
        if cycle.versions.is_empty() {
            return Ok(None);
        }
        // An unselected member can enable an edge. Only on failure, recover the incoming
        // bindings of the shared feature set from its own walk, including the host role.
        if let Some(floor) = &self.floor {
            let mut scopes: Vec<_> = floor.keys().copied().filter(|scope| scope.0 == domain).collect();
            scopes.sort_unstable();
            let triple = &self.facts[Target::REQUESTED.facts].1.target;
            for scope in scopes {
                let seeded: FastSet<_> = self
                    .nodes
                    .iter()
                    .filter(|node| {
                        affected[node.package]
                            && node.domain == domain
                            && (node.dev || self.fixtures) == scope.1
                            && node
                                .features
                                .iter()
                                .any(|(_, cause)| matches!(cause, Cause::Domain { .. }))
                    })
                    .map(|node| {
                        let pkg = &self.pkgs[node.package];
                        (pkg.dir, pkg.place)
                    })
                    .collect();
                if seeded.is_empty() {
                    continue;
                }
                let walk = DomainFeatures::walk(cx, &self.root, scope, triple).await?;
                let pending = walk
                    .pkgs
                    .iter()
                    .enumerate()
                    .filter_map(|(at, pkg)| seeded.contains(&(pkg.dir, pkg.place)).then_some(at))
                    .collect();
                if walk.conditions(domain, pending, &mut cycle).is_none() {
                    return Ok(None);
                }
            }
        }
        Ok(Some((domain, cycle)))
    }

    /// Trace incoming edges to fixed workspace requirements. Each package enters the queue
    /// through a cycle node or through a distinct binding of this walk.
    fn conditions(&self, domain: usize, mut pending: Vec<usize>, cycle: &mut resolve::Cycle) -> Option<Vec<bool>> {
        let mut incoming = vec![Vec::new(); self.pkgs.len()];
        for (&(from, scope, dep), &to) in &self.bound {
            if let Some(to) = to
                && scope == domain
            {
                incoming[to].push((from, dep));
            }
        }
        let names = self.names.read();
        let identity = |index: usize| {
            let pkg = &self.pkgs[index];
            let (_, bucket, source) = resolve::identity_of(&pkg.identity(&names))?;
            Some((source, pkg.package.name, bucket))
        };
        let mut seen = vec![false; self.pkgs.len()];
        while let Some(to) = pending.pop() {
            let pkg = &self.pkgs[to];
            if pkg.domain.is_some() || std::mem::replace(&mut seen[to], true) {
                continue;
            }
            let key = identity(to)?;
            let version = (key.clone(), pkg.package.version.as_deref()?.clone());
            if !cycle.versions.contains(&version) {
                cycle.versions.push(version);
            }
            incoming[to].sort_unstable();
            for &(from, index) in &incoming[to] {
                let parent = &self.pkgs[from];
                let DepTarget::External(dep) = &parent.package.deps[index].target else {
                    continue;
                };
                let owner = if parent.domain.is_some() {
                    None
                } else {
                    pending.push(from);
                    Some(identity(from)?)
                };
                let binding = ((owner, key.0.clone(), key.1, dep.version.clone()), key.2);
                if !cycle.bindings.contains(&binding) {
                    cycle.bindings.push(binding);
                }
            }
        }
        Some(seen)
    }

    /// The unit graph: each crate of each node, each after its inputs, with the settings of its class on its target, then
    /// those of its package in the profile. `targets` holds the profile on each target, in the order of the facts of the
    /// walk. The graph also holds the doctests of `roots`.
    fn units(
        &self,
        cx: &Cx<'_>,
        profile: &str,
        targets: &[OnTarget],
        (roots, doctests): &Roots,
        initial: Option<&Units>,
        failed: &mut Vec<usize>,
    ) -> Result<Units, Failure> {
        let profile = cx.intern(profile)?;
        // Tests, benches, test harnesses, and all their linked crates unwind. libtest requires unwinding, and
        // unwinding crates cannot link aborting crates. A binary that a test runs links no harness, so it and its
        // crates keep the panic of the profile, as in Cargo. A crate can then build both ways. Each target thus has
        // six sets: its classes, then its classes unwound. A target that aborts by default aborts in each set.
        let mut codegen = initial.map(|plan| plan.codegen.clone()).unwrap_or_default();
        let settings: Vec<Id<Codegen>> = (targets.iter().zip(&self.facts))
            .flat_map(|(profile, (_, facts))| {
                let classes = profile.classes.clone();
                let aborts = facts.has("panic", Some("abort"));
                let unwound = classes.clone().map(|codegen| Codegen {
                    panic: Some(if aborts { "abort" } else { "unwind" }),
                    ..codegen
                });
                classes.into_iter().chain(unwound)
            })
            .map(|settings| distinct(&mut codegen, settings))
            .collect();
        let triples: Vec<Sym> = self
            .facts
            .iter()
            .map(|(_, facts)| cx.intern(&facts.target))
            .collect::<Result<_, _>>()?;
        let mut slots: Vec<Slot> = Vec::new();
        let mut slot = FastMap::default();
        let mut ignored = Vec::new();
        for (node, state) in self.nodes.iter().enumerate() {
            let package = &self.pkgs[state.package].package;
            for &(krate, harness) in &state.crates {
                let case = &package.crates[krate];
                if case.set.is_some() && !(case.when.as_ref()).is_none_or(|when| self.holds(node, case.kind, when)) {
                    continue;
                }
                if let (Some(set), Some(ignore)) = (case.set, &case.ignore)
                    && self.holds(node, case.kind, ignore)
                {
                    ignored.push((package.name, set, cx.intern(&ignore.to_string())?, case.name));
                    continue;
                }
                slot.insert((node, krate, harness), slots.len());
                slots.push((node, krate, harness));
            }
        }
        ignored.sort_unstable();
        ignored.dedup();
        let ignored = ignored
            .into_iter()
            .map(|(package, set, ignore, _)| (package, set, ignore))
            .collect();
        let mut outputs = FastMap::default();
        let mut parents = FastMap::default();
        let mut producers = Vec::with_capacity(self.generators.len());
        for (exe, owner, task) in &self.generators {
            let Some(&index) = slot.get(exe) else {
                return Err(vec![Diagnostic::error(
                    "SR4003",
                    format!("the features of `{}` exclude its generator", task.name),
                )]);
            };
            for path in &task.outputs {
                let scope = if path.starts_with("target/") { None } else { *owner };
                let key = path.to_lowercase();
                let conflict = |old: &str| {
                    vec![Diagnostic::error(
                        "SR1003",
                        format!("outputs of tasks `{old}` and `{}` conflict at `{path}`", task.name),
                    )]
                };
                for (end, _) in key.match_indices('/') {
                    let parent = (scope, key.split_at(end).0.to_owned());
                    if let Some(&old) = outputs.get(&parent) {
                        return Err(conflict(old));
                    }
                    parents.insert(parent, task.name.as_str());
                }
                let file = (scope, key);
                if let Some(&old) = parents.get(&file) {
                    return Err(conflict(old));
                }
                if let Some(old) = outputs.insert(file, task.name.as_str()) {
                    return Err(conflict(old));
                }
            }
            producers.push((index, *owner, task));
        }
        let mut files = Vec::new();
        let edges: Vec<Vec<(Edge, usize)>> = (slots.iter())
            .map(|&(node, krate, harness)| self.inputs(node, krate, harness, &slot, &mut files))
            .collect::<Result<_, _>>()
            .map_err(|error| vec![error])?;
        // The doctests of a library link the inputs of its test harness, also when no root needs the harness.
        let harnesses: Vec<(usize, usize)> = (doctests.iter())
            .filter_map(|&(node, lib)| Some((*slot.get(&(node, lib, false))?, *slot.get(&(node, lib, true))?)))
            .collect();
        // Each variant of a slot: unwound or not. A root unwinds when it is a test, a bench, a harness, or the library
        // of doctests, which rustdoc builds to unwind, as Cargo builds it for `cargo test`. A compile-fail case unwinds
        // too, so it takes the libraries of the tests. An input takes the variant of its unit, but a binary that a test
        // runs does not unwind.
        let unwinds = |index: usize| {
            let (node, krate, harness) = slots[index];
            let kind = self.pkgs[self.nodes[node].package].package.crates[krate].kind;
            let doctested = harnesses.iter().any(|&(lib, _)| lib == index);
            harness || doctested || matches!(kind, CrateKind::Test | CrateKind::Bench | CrateKind::Ui)
        };
        let below = |unwind: bool, edge: Edge| unwind && !matches!(edge, Edge::Exe | Edge::File(_) | Edge::Generate);
        let mut needed = vec![[false; 2]; slots.len()];
        let mut queue: Vec<(usize, bool)> = (roots.iter())
            .filter_map(|&(node, krate)| slot.get(&(node, krate.0, krate.1)))
            .map(|&index| (index, unwinds(index)))
            .collect();
        queue.extend(producers.iter().map(|&(index, ..)| (index, false)));
        for &(_, harness) in &harnesses {
            queue.extend((edges[harness].iter()).map(|&(edge, input)| (input, below(true, edge))));
        }
        while let Some((index, unwind)) = queue.pop() {
            if !std::mem::replace(&mut needed[index][usize::from(unwind)], true) {
                queue.extend((edges[index].iter()).map(|&(edge, input)| (input, below(unwind, edge))));
            }
        }
        let mut variant = vec![[0; 2]; slots.len()];
        let mut variants: Vec<Variant> = Vec::new();
        for (index, needed) in needed.iter().enumerate() {
            for unwind in [false, true].into_iter().filter(|&unwind| needed[usize::from(unwind)]) {
                variant[index][usize::from(unwind)] = variants.len();
                variants.push((index, unwind));
            }
        }
        let inputs: Vec<Vec<(Edge, usize)>> = (variants.iter())
            .map(|&(index, unwind)| {
                (edges[index].iter())
                    .map(|&(edge, input)| (edge, variant[input][usize::from(below(unwind, edge))]))
                    .collect()
            })
            .collect();
        let mut setting_of = self.settings_of(cx, (targets, &settings), (&slots, &variants), &mut codegen)?;
        self.defer_debug((&slots, &variants, &triples), targets, &mut codegen, &mut setting_of);
        let names = cx.names().read();
        let conflicts = self.conflicts(&names, &slots, &variants);
        if !conflicts.is_empty() {
            return Err(conflicts);
        }
        let mut order =
            super::dependency_order(inputs.len(), |at| &inputs[at], |&(_, input)| input).map_err(|cycle| {
                // Only a build with several targets names them. There, an entry that holds for each target is the reason.
                let mixed = triples.iter().any(|&triple| triple != triples[0]);
                failed.extend(cycle.iter().map(|&index| slots[variants[index].0].0));
                let units: Vec<String> = (cycle.iter())
                    .map(|&index| {
                        let (node, krate, _) = slots[variants[index].0];
                        let state = &self.nodes[node];
                        let krate = &self.pkgs[state.package].package.crates[krate];
                        let triple = triples[state.target.for_crate(krate.kind).facts];
                        match mixed {
                            true => format!("`{}` for `{}`", names.text(krate.name), names.text(triple)),
                            false => format!("`{}`", names.text(krate.name)),
                        }
                    })
                    .collect();
                vec![Diagnostic::error(
                    "SR4002",
                    format!("the inputs of units form a cycle: {}", units.join(" → ")),
                )]
            })?;
        // A crate of an independent workspace, such as a fuzz crate, links a member of another workspace by its path. The
        // member and such a library are one unit when all else is equal, and that unit has the lints and the manifest
        // of the member. trybuild names the files of a path package by a rule of their own, so a library that a
        // compile-fail case links keeps its unit.
        let mut by_path: Vec<bool> = (variants.iter())
            .map(|&(slot, _)| {
                let pkg = &self.pkgs[self.nodes[slots[slot].0].package];
                let member = self.members.get(&pkg.package.name).map(|&member| self.pkgs[member].dir);
                pkg.place == Place::Path && member == Some(pkg.dir)
            })
            .collect();
        for (&(slot, _), inputs) in variants.iter().zip(&inputs) {
            let (node, krate, _) = slots[slot];
            if self.pkgs[self.nodes[node].package].package.crates[krate].kind == CrateKind::Ui {
                inputs.iter().for_each(|&(_, input)| by_path[input] = false);
            }
        }
        // The unit of a member comes before each library that can take it, also when the roots reach the library first.
        let mut depth = vec![0; variants.len()];
        for &index in &order {
            let below = inputs[index].iter().map(|&(_, input)| depth[input]).max();
            depth[index] = below.unwrap_or(0) + usize::from(by_path[index]);
        }
        order.sort_by_key(|&index| depth[index]);
        // Equal IDs are one unit: each slot takes the position of the first unit with its ID.
        let mut position = vec![0; variants.len()];
        let mut units = initial.map(|plan| plan.units.clone()).unwrap_or_default();
        let mut seen: FastMap<_, _> = units.iter().enumerate().map(|(i, u)| (*u.id.as_bytes(), i)).collect();
        units.reserve(variants.len());
        for &index in &order {
            let (node, krate, harness) = slots[variants[index].0];
            let state = &self.nodes[node];
            let pkg = &self.pkgs[state.package];
            let krate = &pkg.package.crates[krate];
            let target = state.target.for_crate(krate.kind);
            let mut features = state.features.clone();
            features.sort_by(|a, b| names.text(a.0).cmp(names.text(b.0)));
            let mut cfg = self.cfgs(state, target);
            cfg.sort_by(|a, b| names.text(*a).cmp(names.text(*b)));
            let inputs = ordered(&inputs[index], &position, (&units, &names));
            let triple = triples[target.facts];
            let mut unit = Unit {
                id: B3::from_bytes([0; 32]),
                package: pkg.package.name,
                dir: pkg.dir,
                place: pkg.place,
                krate: krate.name,
                kind: krate.kind,
                // Only a build of a member places a library of a declared type. `lib` is the type of each other library.
                crate_types: match krate.crate_types.0[..] {
                    ["lib"] if pkg.domain.is_none() => crate::project::CrateTypes::default(),
                    _ => krate.crate_types.clone(),
                },
                set: krate.set,
                path: krate.path,
                edition: krate.edition,
                role: target.role,
                compiler: self.facts[target.facts].0,
                triple,
                harness,
                codegen: setting_of[index],
                lto: Lto::Object,
                features,
                cfg,
                inputs,
            };
            if by_path[index] {
                unit.place = Place::Member;
                let id = self.identify(&names, &pkg.package, &unit, &codegen[unit.codegen.index()], &units);
                // The two manifests of the package, `Cargo.toml` and `subrosa.toml`, can name two root files.
                if let Some(&member) = seen.get(id.as_bytes())
                    && (units[member].path, units[member].edition) == (unit.path, unit.edition)
                {
                    position[index] = member;
                    continue;
                }
                unit.place = pkg.place;
            }
            unit.id = self.identify(&names, &pkg.package, &unit, &codegen[unit.codegen.index()], &units);
            position[index] = *seen.entry(*unit.id.as_bytes()).or_insert(units.len());
            if position[index] == units.len() {
                units.push(unit);
            }
        }
        let mut source_files = initial.map(|plan| plan.source_files.clone()).unwrap_or_default();
        for (owner, source, file) in files {
            for (at, &needed) in needed[owner].iter().enumerate() {
                if needed {
                    let unit = |slot: usize| id(position[variant[slot][at]]);
                    source_files.push((unit(owner), unit(source), file.clone()));
                }
            }
        }
        let mut named = initial.map(|plan| plan.roots.clone()).unwrap_or_default();
        let mut rooted = vec![false; units.len()];
        for &(node, krate) in roots {
            if let Some(&index) = slot.get(&(node, krate.0, krate.1)) {
                let index = position[variant[index][usize::from(unwinds(index))]];
                if !std::mem::replace(&mut rooted[index], true) {
                    named.push(id(index));
                }
            }
        }
        let doctests = (harnesses.iter())
            .map(|&(lib, harness)| {
                let linked: Vec<(Edge, usize)> = (edges[harness].iter())
                    .map(|&(edge, input)| (edge, variant[input][usize::from(below(true, edge))]))
                    .collect();
                let lib = id(position[variant[lib][usize::from(unwinds(lib))]]);
                (lib, ordered(&linked, &position, (&units, &names)))
            })
            .collect();
        let mut waiting: Vec<(Sym, (Sym, CrateKind), Vec<Sym>)> = Vec::new();
        let mut seen = FastSet::default();
        for (node, state) in self.nodes.iter().enumerate().filter(|(_, state)| state.root) {
            let package = &self.pkgs[state.package].package;
            for &(index, _) in &state.waiting {
                let krate = &package.crates[index];
                if !seen.insert((package.name, krate.name, krate.kind)) {
                    continue;
                }
                let missing = (krate.requires.iter())
                    .filter(|&&feature| !self.enabled(&names, node, feature))
                    .copied()
                    .collect();
                let named = krate.set.map_or((krate.name, krate.kind), |set| (set, CrateKind::Ui));
                waiting.push((package.name, named, missing));
            }
        }
        Ok(Units {
            profile,
            codegen,
            units,
            source_files,
            roots: named,
            generators: producers
                .into_iter()
                .map(|(index, owner, task)| (id(position[variant[index][0]]), owner, task.clone()))
                .collect(),
            doctests,
            waiting,
            ignored,
            replaced: self.replaced.clone(),
        }
        .with_lto()
        .expect("each planned unit follows its inputs and has a profile"))
    }

    /// Adds a root of [`Role::Lint`] for each crate that a check builds and that Clippy reads, unless a unit already
    /// checks this crate with equal features and cfg. `clippy` is the setting of the project. A vendor ships no Clippy,
    /// so a crate of a custom toolchain takes the lints of `rustc` alone.
    fn lints(&self, mut units: Units, clippy: bool) -> Units {
        let names = self.names.read();
        let mut built = units.built();
        for index in 0..built.len() {
            let unit = &units.units[index];
            let checked =
                || (units.units.iter().zip(&built)).any(|(other, built)| !built && units.same_crate(other, unit));
            let released = self.compiler_of(unit.compiler).selection.custom.is_none();
            let package =
                (built[index] && unit.member() && released).then(|| &self.pkgs[self.members[&unit.package]].package);
            let Some(package) = package.filter(|package| package.linted(clippy) && !checked()) else {
                continue;
            };
            let mut lint = Unit {
                role: Role::Lint,
                lto: Lto::Object,
                ..unit.clone()
            };
            lint.id = self.identify(
                &names,
                package,
                &lint,
                &units.codegen[lint.codegen.index()],
                &units.units,
            );
            units.roots.push(id(units.units.len()));
            units.units.push(lint);
            built.push(false);
        }
        units
    }

    /// Whether the condition `condition` of a case of a `ui` crate of the kind `kind` holds in `node`: a
    /// feature of its package in the node, `miri` false, as `sr test` runs no Miri, `test` true, as in the test crate of
    /// trybuild, `rustversion` on the release of the toolchain, a custom cfg of the node, and each other name on the
    /// facts of the target.
    fn holds(&self, node: usize, kind: CrateKind, condition: &Condition) -> bool {
        let state = &self.nodes[node];
        let target = state.target.for_crate(kind);
        let Some((compiler, facts)) = self.facts.get(target.facts) else {
            return false;
        };
        let compiler = &self.compilers[compiler];
        let names = self.names.read();
        let fact = |name: &str, value: Option<&str>| match (name, value) {
            ("feature", Some(feature)) => Some(state.features.iter().any(|&(name, _)| names.text(name) == feature)),
            ("miri", None) => Some(false),
            ("test", None) => Some(true),
            ("rustversion", Some(atom)) => toolchain::rustversion(atom, &compiler.release, compiler.date.as_deref()),
            _ => Some(match class(name) {
                CfgClass::Custom => self.passed(node, (target, facts), &names, (name, value)),
                CfgClass::Platform | CfgClass::Build => facts.has(name, value),
            }),
        };
        condition.holds(&facts.target, &fact) == Some(true)
    }

    /// The inputs of one slot: each edge and its input slot. SR4029 when two entries that apply give the crate two
    /// packages under one name, which rustc refuses with E0464 only after both compile. Its note names the target and
    /// the requirement and the condition of each entry.
    fn inputs<'a>(
        &'a self,
        node: usize,
        krate: usize,
        harness: bool,
        slot: &FastMap<Slot, usize>,
        files: &mut Vec<(usize, usize, &'a DependencyFile)>,
    ) -> Result<Vec<(Edge, usize)>, Diagnostic> {
        let state = &self.nodes[node];
        let pkg = &self.pkgs[state.package];
        let kind = pkg.package.crates[krate].kind;
        let mut inputs = Vec::new();
        // The package that each name links, and the entry that gives it.
        let mut linked: Vec<(Sym, usize, &Dep)> = Vec::new();
        let links = kind == CrateKind::Bin || kind.dev();
        if let Some(lib) = pkg.lib.filter(|&lib| links && lib != krate)
            && let Some(&input) = self.library(state.package, None, state.target, state, slot)
        {
            inputs.push((Edge::Link(pkg.package.crates[lib].name), input));
        }
        if let Some(build) = pkg.build.filter(|&build| build != krate) {
            inputs.push((Edge::Run, slot[&(node, build, false)]));
        }
        if kind != CrateKind::Build && pkg.domain.is_some() {
            for (exe, owner, task) in &self.generators {
                if *owner == Some(pkg.package.name) && task.private() {
                    inputs.push((Edge::Generate, slot[exe]));
                }
            }
        }
        if matches!(kind, CrateKind::Test | CrateKind::Bench) {
            for (bin, krate) in pkg.package.crates.iter().enumerate() {
                if let Some(&input) = slot.get(&(node, bin, false)).filter(|_| krate.kind == CrateKind::Bin) {
                    inputs.push((Edge::Exe, input));
                }
            }
        }
        let target = state.target.for_crate(kind);
        for (index, dep) in pkg.package.deps.iter().enumerate() {
            if !serves(dep, krate, kind, harness) || !self.applies(node, dep, target) {
                continue;
            }
            for file in state
                .files
                .iter()
                .filter(|file| file.dep == index && file.target == target)
            {
                if let Some(&input) = slot.get(&(file.node, file.krate, false))
                    && !inputs.contains(&(Edge::File(dep.name), input))
                {
                    inputs.push((Edge::File(dep.name), input));
                }
            }
            if !dep.spec().links() {
                continue;
            }
            let (package, own) = match &dep.target {
                DepTarget::Crate(own) => (state.package, Some(*own)),
                DepTarget::Member(name) => (self.members[name], None),
                DepTarget::External(_) => {
                    match self.bound.get(&(state.package, state.domain, index)).copied().flatten() {
                        Some(package) => (package, None),
                        None => continue,
                    }
                }
            };
            // A dependency with no rename takes the name of the library of its package, as in Cargo: the package
            // `md-5` names its library `md5`.
            let pkg = &self.pkgs[package];
            let name = match own.or(pkg.lib) {
                Some(lib) => link_name(dep.name, pkg.package.name, pkg.package.crates[lib].name),
                None => dep.name,
            };
            match linked.iter().find(|(held, ..)| *held == name) {
                Some(&(_, other, first)) if other != package => {
                    let names = self.names.read();
                    let (of, name) = (self.label(state.package), names.text(name));
                    let message = format!(
                        "`{of}` links two packages as `{name}`: `{}` and `{}`",
                        self.label(other),
                        self.label(package)
                    );
                    let entry = |dep: &Dep| {
                        let requirement = match &dep.target {
                            DepTarget::External(written) => written.version.as_ref().map(ToString::to_string),
                            DepTarget::Crate(_) | DepTarget::Member(_) => None,
                        };
                        let requirement = requirement.unwrap_or_else(|| "*".to_owned());
                        match dep.spec().condition() {
                            Some(when) => format!("`{requirement}` where `{when}`"),
                            None => format!("`{requirement}`"),
                        }
                    };
                    let on = (self.facts.get(target.facts)).map_or("", |(_, facts)| facts.target.as_str());
                    let error = Diagnostic::error("SR4029", message).note(format!(
                        "on `{on}`, the entries {} and {} of `{name}` apply together",
                        entry(first),
                        entry(dep)
                    ));
                    let first = &self.pkgs[other];
                    return Err(if first.place == pkg.place && first.package.name == pkg.package.name {
                        error
                            .note("no one version satisfies both requirements")
                            .help("give the entries one requirement, or conditions that never hold together")
                    } else {
                        error.help("give the two packages different local dependency names")
                    });
                }
                Some(_) => {}
                None => linked.push((name, package, dep)),
            }
            // An entry of `[deps]` and one of `[test-deps]` can name one library: the crate links it once.
            let Some(&input) = self.library(package, own, target, state, slot) else {
                continue;
            };
            for file in &dep.spec().files {
                let owner = slot[&(node, krate, harness)];
                if self.pkgs[state.package].build.is_none() {
                    return Err(Diagnostic::error(
                        "SR4003",
                        format!("dependency file `{}` needs a build script", file.name),
                    ));
                }
                if files
                    .iter()
                    .rev()
                    .take_while(|(at, ..)| *at == owner)
                    .any(|(_, _, f)| f.name == file.name)
                {
                    return Err(Diagnostic::error(
                        "SR4003",
                        format!("two dependencies supply file `{}`", file.name),
                    ));
                }
                files.push((owner, input, file));
            }
            if !inputs.contains(&(Edge::Link(name), input)) {
                inputs.push((Edge::Link(name), input));
            }
        }
        Ok(inputs)
    }

    /// The slot of the library of `package` that a crate of `target` in `from` links.
    fn library<'s>(
        &self,
        package: usize,
        own: Option<usize>,
        target: Target,
        from: &Node,
        slot: &'s FastMap<Slot, usize>,
    ) -> Option<&'s usize> {
        let pkg = &self.pkgs[package];
        let library = pkg.linked(own)?;
        let target = if pkg.package.crates[library].kind == CrateKind::ProcMacro {
            target.host()
        } else {
            target
        };
        let node = self
            .index
            .get(&(package, target, from.dev, pkg.domain.unwrap_or(from.domain)))?;
        slot.get(&(*node, library, false))
    }

    /// The node key for `package` reached by a `target` crate in `from`. Host crates or packages reach host nodes, in
    /// `from`'s scope. Members use their own domain. Other packages use `from`'s domain.
    fn reach(&self, package: usize, target: Target, from: &Node) -> (usize, Target, bool, usize) {
        let pkg = &self.pkgs[package];
        let target = if pkg.host() { target.host() } else { target };
        (package, target, from.dev, pkg.domain.unwrap_or(from.domain))
    }

    /// The unit ID: the package, the crate, the context, and the ID and name of each input. The
    /// codegen settings stand in for the profile name, so profiles with equal settings share each unit.
    fn identify(&self, names: &Interner, package: &Package, unit: &Unit, codegen: &Codegen, units: &[Unit]) -> B3 {
        // The state writer, so the settings enter the ID through the encoding that the state file checks.
        let mut e = Writer::into(Hashing::new(digest::Domain::Unit)).with_names(names);
        e.str(names.text(unit.package));
        e.option(package.version.as_ref(), |e, version| e.str(&version.to_string()));
        // A tree in the store enters by the identity of its registry and its name, which holds its checksum.
        match unit.place {
            Place::Member => e.tag(0),
            Place::Path => {
                e.tag(1);
                e.str(names.text(unit.dir));
            }
            Place::Store { identity, .. } => {
                e.tag(2);
                e.str(names.text(identity));
                e.str(names.text(unit.dir));
            }
            // A git package enters by its source and its revision, and its directory in the tree, never a path of the
            // store.
            Place::Git { cargo, .. } => {
                e.tag(3);
                e.str(names.text(cargo));
                let dir = names.text(unit.dir);
                let tree = crate::store::git_tree_of(dir).unwrap_or_default();
                e.str(dir.get(tree.len()..).unwrap_or_default().trim_start_matches('/'));
            }
        }
        e.str(names.text(unit.krate));
        e.u8(unit.kind as u8);
        e.seq(&unit.crate_types.0, |e, word| e.str(word));
        e.u8(unit.role as u8);
        e.str(names.text(unit.triple));
        codegen.encode(&mut e);
        e.bool(unit.harness);
        e.seq(&unit.features, |e, (feature, _)| e.str(names.text(*feature)));
        e.seq(&unit.cfg, |e, cfg| e.str(names.text(*cfg)));
        e.digest(&self.compilers[&unit.compiler].identity);
        let facts = (self.facts.iter())
            .find(|(compiler, facts)| *compiler == unit.compiler && facts.target == names.text(unit.triple));
        let library = facts.and_then(|(_, facts)| facts.library.as_ref());
        e.option(library, |e, library| e.digest(&library.digest));
        e.seq(&unit.inputs, |e, input| match *input {
            Input::Link { name, unit } => {
                e.u8(0);
                e.str(names.text(name));
                e.digest(&units[unit.index()].id);
            }
            Input::File { name, unit } => {
                e.u8(3);
                e.str(names.text(name));
                e.digest(&units[unit.index()].id);
            }
            Input::Run(unit) => {
                e.u8(1);
                e.digest(&units[unit.index()].id);
            }
            // A test reads only the path of a binary, which `exec` keeps stable, so the content of the binary stays
            // out.
            Input::Exe(unit) => {
                e.u8(2);
                e.str(names.text(units[unit.index()].krate));
            }
        });
        e.finish().finish()
    }
}

/// SR4005 when `triple`, a target of the target role, is outside the declared target set `targets`: the
/// lock may lack its requirements. An empty set is open.
fn declared(targets: &[String], triple: &str) -> Result<(), Failure> {
    if targets.is_empty()
        || targets
            .iter()
            .any(|target| toolchain::portable::split(target).is_ok_and(|(base, _)| base == triple))
    {
        return Ok(());
    }
    let message = format!("`{triple}` is not in `[toolchain] targets`");
    Err(vec![
        Diagnostic::error("SR4005", message)
            .note("the lock holds the requirements of the declared targets alone")
            .help(format!(
                "add `{triple}` to `[toolchain] targets` in the root `subrosa.toml`"
            )),
    ])
}

/// The library of `package`: the lib or proc-macro crate named after the package, or the first
/// one. A package with none takes its `cdylib` crate, or else its `staticlib` crate. One crate name alone must have those
/// kinds, and no artifact entry of the package can name it. Cargo has one `[lib]`, and an artifact entry builds its
/// crate for its own target.
fn library(package: &Package) -> Option<usize> {
    let crates = &package.crates;
    let lib = (crates.iter())
        .position(|krate| krate.kind.rust_library() && krate.name == package.name)
        .or_else(|| crates.iter().position(|krate| krate.kind.rust_library()));
    if lib.is_some() {
        return lib;
    }
    let mut names = (crates.iter())
        .filter(|krate| krate.kind.is_library())
        .map(|krate| krate.name);
    let name = names.next().filter(|&name| names.all(|other| other == name))?;
    let named = (package.deps.iter()).any(|dep| {
        dep.spec().artifact.is_some() && matches!(dep.target, DepTarget::Crate(own) if crates[own].name == name)
    });
    let kind = |kind| crates.iter().position(|krate| krate.kind == kind);
    match named {
        true => None,
        false => kind(CrateKind::Cdylib).or_else(|| kind(CrateKind::Staticlib)),
    }
}

/// The library of `package` whose doctests run with `Request::doctests`. `doctest` decides it, not
/// `test`.
pub(crate) fn doctests(package: &Package) -> Option<usize> {
    library(package).filter(|&lib| package.crates[lib].doctest)
}

/// A dependency named after its package links under the library name. A rename keeps its alias.
pub(crate) fn link_name<T: Eq>(alias: T, package: T, library: T) -> T {
    if alias == package { library } else { alias }
}

/// Whether the entry `dep` serves the crate `krate` of `kind`, built as a test harness or not.
fn serves(dep: &Dep, krate: usize, kind: CrateKind, harness: bool) -> bool {
    match dep.krate {
        Some(own) => usize::try_from(own) == Ok(krate),
        None => dep.class.serves(kind, harness),
    }
}

/// A slot of the unit graph: its node, the place of its crate in its package, and whether it is the test harness of that
/// crate.
type Slot = (usize, usize, bool);

/// A variant of a slot: the slot, and whether it unwinds.
type Variant = (usize, bool);

/// The place of `item` in `items`, which holds each distinct item once: its place there, else a new place.
fn distinct<T: PartialEq>(items: &mut Vec<T>, item: T) -> Id<T> {
    let index = items.iter().position(|known| *known == item);
    id(index.unwrap_or_else(|| {
        items.push(item);
        items.len() - 1
    }))
}

/// The inputs of a unit, from its `edges` to variants, each at its unit in `position` of `units`: the run first, then
/// links by extern name, then binaries by crate name, then files.
fn ordered(edges: &[(Edge, usize)], position: &[usize], (units, names): (&[Unit], &Interner)) -> Vec<Input> {
    let mut inputs: Vec<Input> = (edges.iter())
        .map(|&(edge, input)| {
            let unit = id(position[input]);
            match edge {
                Edge::Link(name) => Input::Link { name, unit },
                Edge::Run | Edge::Generate => Input::Run(unit),
                Edge::Exe => Input::Exe(unit),
                Edge::File(name) => Input::File { name, unit },
            }
        })
        .collect();
    let rank = |input: &Input| match *input {
        Input::Run(_) => (0, "", "", 0),
        Input::Link { name, .. } => (1, names.text(name), "", 0),
        Input::Exe(unit) => (2, names.text(units[unit.index()].krate), "", 0),
        Input::File { name, unit } => (
            3,
            names.text(name),
            names.text(units[unit.index()].krate),
            units[unit.index()].kind as u8,
        ),
    };
    inputs.sort_by(|a, b| rank(a).cmp(&rank(b)));
    inputs
}

/// The roots of a request, each as a node and a crate, and its doctests, each as a node and the crate of its library.
type Roots = (Vec<(usize, (usize, bool))>, Vec<(usize, usize)>);

/// An edge of a slot, before its input has a unit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    /// A library that it links, with the extern name.
    Link(Sym),
    /// The run of the build script of its package.
    Run,
    /// A host program that produces a private file.
    Generate,
    /// A binary of its package.
    Exe,
    /// A complete file, with its dependency name.
    File(Sym),
}

/// What an edge binds once the walk reads its solution: a member, a path package, a tree of a registry version, or a
/// git source.
enum Next {
    Member(usize),
    Path(String),
    Tree(Arc<str>, Version, crate::digest::Sha256),
    /// A git package: its source, the revision and the directory of its record, and the identity of the record.
    Git(Source, String, Option<String>, String),
}

/// An ID from a position.
fn id<T>(index: usize) -> Id<T> {
    Id::from_index(index).unwrap_or(Id::from_raw(u32::MAX))
}
