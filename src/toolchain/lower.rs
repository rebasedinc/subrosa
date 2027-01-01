//! Lowering: the invocation of each compile and build-script run of a plan. A value that the machine or
//! another action decides stays a symbol until execution gives it a path. The plan keeps only what lowering reads,
//! and each reader lowers an action when it needs it.

use std::{
    borrow::Cow,
    collections::BTreeSet,
    fmt::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    digest::{self, B3},
    engine::{Cx, Failure},
    format::{
        cfg::setting,
        directives::Scope,
        json::Writer as Json,
        semver::Version,
        state::{Decoder, Persist, Writer, persist},
    },
    model::{Id, Interner, Sym, hash::FastSet},
    plan::{Artifact, Codegen, Input, Lto, Place, Role, Unit, Units},
    project::{Cfg, CrateKind, Lint, Package},
    toolchain::{Facts, Sanitizer},
    view::cargo::target_name,
};

/// The lint severity of the compile of a member. It enters no invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Lints {
    /// The crate of the compile, which a denied warning fails.
    pub(crate) krate: String,
    /// Each lint that the compile denies, by the name that rustc gives as the code of its diagnostics, sorted.
    pub(crate) deny: Vec<String>,
    /// Whether the compile denies each warning.
    pub(crate) warnings: bool,
    /// Whether Clippy checks the crate in another action, which gives each lint of its source.
    pub(crate) elsewhere: bool,
}

impl Lints {
    /// Whether the severity makes a warning with `code` an error. As in rustc (`ignore_deny_warnings`), a denial of all
    /// warnings leaves two lints as warnings, and only their own level denies them.
    pub(crate) fn denies(&self, code: Option<&str>) -> bool {
        let exempt = matches!(code, Some("linker_messages" | "forbidden_lint_groups"));
        self.warnings && !exempt
            || code.is_some_and(|code| self.deny.binary_search_by(|lint| lint.as_str().cmp(code)).is_ok())
    }
}

persist!(Lints {
    krate,
    deny,
    warnings,
    elsewhere
});

/// What the plan decides for the incremental slot of a compile.
#[derive(Debug)]
pub(crate) struct SlotPlan {
    /// The full identity of the unit and its selected compiler driver.
    pub(crate) unit: B3,
    /// `check` or `clippy` for a compile that stops at metadata, by its driver, and `build` for one that makes code.
    pub(crate) mode: &'static str,
    /// Whether rustc writes through the link `out` of the slot.
    pub(crate) through: bool,
    /// Whether the compile reads each library that it links through a hard link in the slot.
    pub(crate) libraries: bool,
    /// Whether a new slot starts from the newest slot of its unit in another worktree ([`Lowering::seeds`]).
    pub(crate) seed: bool,
    /// Whether the store keeps the split debug files of the compiles of the unit ([`Lowering::splits`]).
    pub(crate) split: bool,
}

/// A value that the machine or another action decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symbol {
    /// The project root.
    Root,
    /// A package path outside the workspace. Resolve its leading parents and retain each symlink name.
    ExternalRoot,
    /// The root of the store, which holds the trees of registry versions.
    Store,
    /// The output directory of an action, by its index in the plan.
    Output(u32),
    /// The output directory of a library that the compile links (`--extern`), by its index in the plan. Execution can
    /// give it through the slot of the compile. The plan and the key name it as an output.
    Link(u32),
    /// The output directory of each library in a unit's input closure, in plan order. The argument repeats for each.
    Closure(Id<Unit>),
    /// The output directory of this action.
    Out,
    /// The final file of the binary of a unit, in `target/`.
    Exe(Id<Unit>),
    /// The output directory of an artifact file that a crate takes, by the index of its producer in the plan. The key
    /// names the producer alone. The observed set of a compile that read the variable holds the digest of the file.
    Taken(u32),
    /// The directory in `target/` of the artifact file of a unit that a test crate takes. The executor places the file
    /// before the lookup of the compile, and the observed set of the compile holds its digest, unless a complete trace
    /// proves that no process of the compile read it.
    File(Id<Unit>),
    /// A directory that integration tests and benches can write.
    Scratch,
    /// The doc directory of the worktree, where a local step of `sr doc` writes.
    Doc,
    /// The number of jobs that a build script can run.
    Jobs,
    /// subrosa, which build-time code runs as `$CARGO`.
    Cargo,
    /// The `cargo` of the toolchain, which a program of `sr run` and `sr test` gets as `$CARGO`.
    ToolchainCargo,
    /// The `rustc` of the toolchain.
    Rustc,
    /// The `rustdoc` of the toolchain.
    Rustdoc,
    /// The `rustfmt` of the toolchain.
    Rustfmt,
    /// The `clippy-driver` of the toolchain.
    Clippy,
    /// The fact collector of the toolchain, which a check of a member loads. The key holds the key of the collector.
    Collector,
    /// The sysroot of the toolchain, which `RUSTUP_TOOLCHAIN` names, so a proxy of rustup runs the selected toolchain.
    Sysroot,
    /// The private writable state of the current compile.
    Incremental,
    /// The linker entry beside the stable output link.
    SlotLinker,
    /// The remap of the split debug files of an incremental Linux compile with debug information: its output
    /// directory, `=`, and the directory of the store that keeps each such file of its unit.
    Split,
    /// The directory of the output directory of a link that only proves that it links (`Lowering::proves`), which goes
    /// before the seal.
    Proof,
}

impl Symbol {
    /// The name of the symbol: the plan prints it in braces, and the key encodes it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::ExternalRoot => "external-root",
            Self::Store => "store",
            Self::Output(_) | Self::Link(_) | Self::Taken(_) => "output",
            Self::Closure(_) => "closure",
            Self::Out => "out",
            Self::Exe(_) => "exe",
            Self::File(_) => "file",
            Self::Scratch => "scratch",
            Self::Doc => "doc",
            Self::Jobs => "jobs",
            Self::Cargo => "cargo",
            Self::ToolchainCargo => "toolchain-cargo",
            Self::Rustc => "rustc",
            Self::Rustdoc => "rustdoc",
            Self::Rustfmt => "rustfmt",
            Self::Clippy => "clippy-driver",
            Self::Collector => "collector",
            Self::Sysroot => "sysroot",
            Self::Incremental => "incremental",
            Self::SlotLinker => "slot-linker",
            Self::Split => "split",
            Self::Proof => "proof",
        }
    }
}

/// An argument or an environment value. It borrows its text from lowering for one call of a [`Sink`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arg<'a> {
    /// Plain text.
    Text(&'a str),
    /// `before`, then the value of `at`, then `after`.
    At {
        /// The text before the value.
        before: &'a str,
        /// The value.
        at: Symbol,
        /// The text after the value.
        after: &'a str,
    },
}

/// Invocation encoding order: program, working directory, arguments in order, then the
/// complete environment sorted by variable name.
pub trait Sink {
    /// The program.
    fn program(&mut self, program: Arg<'_>);
    /// The working directory.
    fn dir(&mut self, dir: Arg<'_>);
    /// The next argument: a line of the argument file of `rustc`.
    fn arg(&mut self, arg: Arg<'_>);
    /// The next variable.
    fn var(&mut self, name: &str, value: Arg<'_>);
    /// Binds the selected compiler backend to a key. Process arguments already select the library.
    fn backend(&mut self, _identity: &B3, _file: &B3) {}
    /// Binds a standard library that the `rustc` of the action reads to its key.
    fn library(&mut self, _digest: &B3) {}
    /// The variable `name` that the invocation key omits, or `None` when unset.
    /// Compiler dep-info identifies named reads. The run of a build script keys each variable that it gets.
    fn unkeyed(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value {
            self.var(name, Arg::Text(value));
        }
    }
    /// What the action `run` discovered, when the sink knows it. A plan knows nothing of a
    /// run, so it shows each compile before discovery.
    fn found(&self, _run: u32) -> Option<Arc<Found>> {
        None
    }
}

/// What the run of a build script discovered: the parts that it adds to the compiles that read it. Each
/// list keeps the order of the output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// `--cfg` of each compile of the package.
    pub(crate) cfgs: Vec<Part>,
    /// `--check-cfg` of each compile of the package.
    pub(crate) checks: Vec<Part>,
    /// The variables of each compile of the package, by name.
    pub(crate) env: Vec<(String, Part)>,
    /// `-l` of the library of the package, or of each compile when the package has no library.
    pub(crate) libs: Vec<Part>,
    /// `-L` of each compile that links the run.
    pub(crate) search: Vec<Part>,
    /// `-C link-arg=` of the compiles of the package that the scope names.
    pub(crate) args: Vec<(Scope, Part)>,
    /// `DEP_<LINKS>_<KEY>` of each run that needs the run, by key.
    pub(crate) metadata: Vec<(String, Part)>,
    /// Whether the output directory of the run holds the private copy of its package, which the run changed. Each compile
    /// of the package then reads the copy.
    pub(crate) private: bool,
}

/// A discovered value. Replaces the first output-directory, store-root, or project-root occurrence with `Out`,
/// `Store`, or `Root` at its byte offset. Records thus retain no worktree or store paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub(crate) text: String,
    pub(crate) at: Option<(u32, Symbol)>,
}

impl Part {
    /// The value for an action that reads run `run`: `Out` is the output directory of that run.
    fn arg(&self, run: u32) -> Arg<'_> {
        let split = (self.at).and_then(|(at, symbol)| Some((self.text.split_at_checked(at as usize)?, symbol)));
        match split {
            None => Arg::Text(&self.text),
            Some(((before, after), symbol)) => {
                let at = if symbol == Symbol::Out {
                    Symbol::Output(run)
                } else {
                    symbol
                };
                Arg::At { before, at, after }
            }
        }
    }
}

/// Each part goes to both sinks, the first sink first.
impl<A: Sink, B: Sink> Sink for (A, B) {
    fn program(&mut self, program: Arg<'_>) {
        self.0.program(program);
        self.1.program(program);
    }

    fn dir(&mut self, dir: Arg<'_>) {
        self.0.dir(dir);
        self.1.dir(dir);
    }

    fn arg(&mut self, arg: Arg<'_>) {
        self.0.arg(arg);
        self.1.arg(arg);
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        self.0.var(name, value);
        self.1.var(name, value);
    }

    fn unkeyed(&mut self, name: &str, value: Option<&str>) {
        self.0.unkeyed(name, value);
        self.1.unkeyed(name, value);
    }

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.0.found(run).or_else(|| self.1.found(run))
    }
}

impl<S: Sink> Sink for Option<S> {
    fn program(&mut self, program: Arg<'_>) {
        if let Some(sink) = self {
            sink.program(program);
        }
    }

    fn dir(&mut self, dir: Arg<'_>) {
        if let Some(sink) = self {
            sink.dir(dir);
        }
    }

    fn arg(&mut self, arg: Arg<'_>) {
        if let Some(sink) = self {
            sink.arg(arg);
        }
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        if let Some(sink) = self {
            sink.var(name, value);
        }
    }

    fn unkeyed(&mut self, name: &str, value: Option<&str>) {
        if let Some(sink) = self {
            sink.unkeyed(name, value);
        }
    }

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.as_ref()?.found(run)
    }
}

/// How a link names each file that its linker read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listing {
    /// The trace of the link: it sees what the linker reads. Applies on Linux, Apple targets, and MSVC targets.
    /// macOS uses Xcode `clang`. MSVC uses `link.exe` or toolchain lld.
    Traced,
    /// A linker for which subrosa has no input list or trace.
    None,
}

/// What a compile emits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Metadata for target units: `sr check`.
    Check,
    /// Each output: `sr build`.
    Build,
}

/// Which reader gets the package variables. Only a plain compile can rely on dep-info alone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PackageEnv {
    Compile,
    Script,
    Other,
}

/// The virtual directory of generated sources in local compiler and debugger output.
pub(crate) const GENERATED_PREFIX: &str = "sr-generated";

/// The facts of one package that its invocations read. The cfg declarations keep only
/// their `--check-cfg` text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Abi {
    pub(crate) version: Option<Box<Version>>,
    description: Option<Sym>,
    homepage: Option<Sym>,
    license: Option<Sym>,
    license_file: Option<Sym>,
    repository: Option<Sym>,
    readme: Option<Sym>,
    rust_version: Option<Sym>,
    /// `cfg(feature, values(…))` with each declared feature, then one `cfg(…)` for each `[cfg]` entry.
    checks: Vec<Sym>,
    /// Its own lints, which replace those of the root by name.
    lints: Vec<Lint>,
    /// Whether it takes no lint of the root: `[lints] workspace = false`.
    apart: bool,
    /// Whether a check gives the crates of the member to Clippy ([`Package::linted`]).
    pub(crate) clippy: bool,
    pub(crate) links: Option<Sym>,
    /// Whether it is a root package of the request.
    primary: bool,
    /// The kind and the name of each crate but the build script: what the link arguments of its run apply to.
    pub(crate) crates: Vec<(CrateKind, Sym)>,
    /// The kind and the name of each crate with `doc = false`, which `sr doc` leaves out.
    pub(crate) undocumented: Vec<(CrateKind, Sym)>,
    /// The custom cfgs that its manifest declares, for the check of the `cfg` list of a dependent after its run.
    pub(crate) cfgs: Vec<Cfg>,
}

impl Abi {
    /// The facts of `package`. A member also declares its `[cfg]` entries: Cargo applies `[lints]` only to its own
    /// packages, and a third-party package caps its lints. A member runs Clippy where `clippy` holds, the root table.
    pub(crate) fn of(
        cx: &Cx<'_>,
        package: &Package,
        (member, primary): (bool, bool),
        clippy: bool,
    ) -> Result<Self, Failure> {
        let text = |text: &Option<String>| text.as_deref().map(|text| cx.intern(text)).transpose();
        let names = cx.names().read();
        let quoted = |values: &mut dyn Iterator<Item = Sym>| -> String {
            let values: Vec<String> = values.map(|value| format!("\"{}\"", names.text(value))).collect();
            values.join(", ")
        };
        // Cargo writes the features in name order.
        let mut features: Vec<Sym> = package.features.iter().map(|feature| feature.name).collect();
        features.sort_by(|a, b| names.text(*a).cmp(names.text(*b)));
        let mut checks = vec![format!("cfg(feature, values({}))", quoted(&mut features.into_iter()))];
        let cfgs = if member { &package.cfgs[..] } else { &[] };
        for cfg in cfgs {
            checks.push(if cfg.values.is_empty() {
                format!("cfg({})", names.text(cfg.name))
            } else {
                format!(
                    "cfg({}, values({}))",
                    names.text(cfg.name),
                    quoted(&mut cfg.values.iter().copied())
                )
            });
        }
        drop(names);
        Ok(Self {
            version: package.version.clone(),
            description: text(&package.description)?,
            homepage: text(&package.homepage)?,
            license: text(&package.license)?,
            license_file: text(&package.license_file)?,
            repository: text(&package.repository)?,
            readme: text(&package.readme)?,
            rust_version: text(&package.rust_version)?,
            checks: checks.iter().map(|check| cx.intern(check)).collect::<Result<_, _>>()?,
            lints: package.lints.clone(),
            apart: package.apart,
            clippy: member && package.linted(clippy),
            links: package.links,
            primary,
            crates: (package.crates.iter())
                .filter(|krate| krate.kind != CrateKind::Build)
                .map(|krate| (krate.kind, krate.name))
                .collect(),
            undocumented: (package.crates.iter())
                .filter(|krate| krate.kind.documented() && !krate.doc)
                .map(|krate| (krate.kind, krate.name))
                .collect(),
            cfgs: package.cfgs.clone(),
        })
    }
}

/// What lowering reads beyond the units: the package facts, the runs, and the facts of the toolchain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lowering {
    pub(crate) abi: Vec<Abi>,
    /// The package facts of each unit, as an index of `abi`.
    pub(crate) package: Vec<u32>,
    /// Each run: the build script, and the unit whose context it runs in.
    pub(crate) runs: Vec<(Id<Unit>, Id<Unit>)>,
    /// The action of the run that each unit needs.
    pub(crate) run_of: Vec<Option<u32>>,
    /// The twin of each host library whose compile is that of a library of the target role, by its unit.
    /// The host library lowers to the invocation of its twin.
    pub(crate) twins: Vec<Option<u32>>,
    /// Whether a host library lowers to the compile of each unit, its twin. That compile then emits object code for the
    /// link of the host, also where LTO of the target needs only its bitcode.
    pub(crate) shared: Vec<bool>,
    pub(crate) lints: Vec<Lint>,
    /// Each compiler of the plan, that of the request first.
    pub(crate) compilers: Vec<Compiler>,
    /// Units that emit complete code, also for an artifact need in check mode.
    pub(crate) builds: Vec<bool>,
    /// Whether the compile of each unit keeps a record of its unused direct aliases. The lowering of the
    /// plan decides it for each unit (`plan::actions`).
    pub(crate) unused_externs: Vec<bool>,
    /// Whether the host program handles private MSVC links.
    pub(crate) msvc_entry: bool,
    /// Whether the request builds once (`Request::once`), so no unit is incremental.
    pub(crate) once: bool,
    /// Per unit, whether its script uses versioned names and whether its compile reads such names.
    /// A dependency can supply those names in its metadata. A plan with no such source keeps this empty.
    pub(crate) generated: Vec<(bool, bool)>,
    /// Whether the request runs tests (`Request::tests`), so each example that it links proves only that it links
    /// ([`Lowering::proves`]).
    pub(crate) tests: bool,
    /// The sanitizer of the request, whose facts each unit of the target role takes.
    pub(crate) sanitizer: Option<Sanitizer>,
    pub(crate) mode: Mode,
    /// Whether each compile can load a proc macro, also through a library that re-exports it.
    pub(crate) expands: Vec<bool>,
    /// Whether each compile keeps the debug information of the units that it links, as Cargo decides it
    /// (`plan::actions`).
    pub(crate) debugged: Vec<bool>,
    /// The configuration of Clippy, in check mode where a member runs Clippy.
    pub(crate) clippy: Option<Clippy>,
    /// Each entry of the root `[env]` that names the deployment target of an OS of Apple ([`DEPLOYMENT`]), with its
    /// value.
    pub(crate) deployment: Vec<(Sym, Sym)>,
    /// The steps of a doc request, in plan order. Each other request has none.
    pub(crate) steps: Vec<Step>,
    /// Each crate that the docs leave out for another crate of its name, beside the crate that stays (SR4027).
    pub(crate) left: Vec<(Id<Unit>, Id<Unit>)>,
}

/// What lowering reads of one compiler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Compiler {
    /// The compiler, as [`Unit::compiler`] names it.
    pub(crate) name: usize,
    /// What selects it.
    pub(crate) selection: super::Selection,
    /// The digest of its identity.
    pub(crate) identity: B3,
    /// The facts of its host, then those of each other target that it builds for, with the sanitizer of the role.
    pub(crate) facts: Vec<(Sym, Facts)>,
    /// Artifact output prefixes and extensions, by triple and crate kind.
    pub(crate) files: Vec<(Sym, CrateKind, (String, String))>,
    /// Whether it checks cfg names (the `check-cfg` capability).
    pub(crate) check_cfg: bool,
    /// Whether a crate can start from the metadata of its inputs (the `json-artifacts` capability).
    pub(crate) pipelined: bool,
    /// Whether it supports a library with separate metadata (`-C embed-metadata`).
    pub(crate) embed_metadata: bool,
    /// Whether it has its own lld for a C driver (the `lld` capability).
    pub(crate) lld: bool,
    /// Whether it has its own lld as an MSVC linker (the `lld-link` capability).
    pub(crate) lld_link: bool,
    /// Whether it remaps the working directory of a compile (the `remap-cwd-prefix` capability).
    pub(crate) remap_cwd: bool,
    /// Whether it reports its built-in LLVM version.
    pub(crate) builtin_llvm: bool,
    /// The selected libraries of its backends, sorted by codegen profile.
    pub(crate) backends: Vec<(u32, super::Backend)>,
    /// Whether it is a nightly, so an instrumented compile also takes `--cfg coverage_nightly`.
    pub(crate) nightly: bool,
    /// Whether the built-in profile of its units is `release`, `bench`, `dist`, `profiling`, or `fuzz`.
    pub(crate) release: bool,
    /// The identity of its `clippy-driver`, in check mode where a member runs Clippy: the SHA-256 of the gzip archive
    /// of its component, else the BLAKE3 of the binary.
    pub(crate) clippy: Option<B3>,
    /// The key of the fact collector that each check of a member loads (`evidence::collected`), while the store holds it
    /// (`Toolchain::collector`). A stable compiler loads it with `RUSTC_BOOTSTRAP` for that crate alone.
    pub(crate) collector: Option<B3>,
}

/// One run of rustdoc for one documented crate of a doc request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// The unit of its crate.
    pub(crate) unit: Id<Unit>,
    /// Whether it is a shared step: its crate, and each unit that it reaches, are of a tree of the store.
    pub(crate) shared: bool,
    /// Whether the request documents its crate: each shared step unless `--no-deps` applies.
    /// A local step of a crate that the root crates of the request reach, or with `--no-deps` of a root crate and of the
    /// library of its package.
    pub(crate) requested: bool,
    /// Whether it documents the private items of its crate: each root binary, and each root crate with
    /// `--document-private-items`.
    pub(crate) private: bool,
    /// The steps that it waits for, by their index.
    pub(crate) after: Vec<u32>,
}

/// The variable of the deployment target of each OS of Apple, which rustc reads in a compile and a link for a target
/// of that OS, with no record in dep-info.
pub(crate) const DEPLOYMENT: [(&str, &str); 5] = [
    ("macos", "MACOSX_DEPLOYMENT_TARGET"),
    ("ios", "IPHONEOS_DEPLOYMENT_TARGET"),
    ("tvos", "TVOS_DEPLOYMENT_TARGET"),
    ("watchos", "WATCHOS_DEPLOYMENT_TARGET"),
    ("visionos", "XROS_DEPLOYMENT_TARGET"),
];

/// The configuration that a Clippy compile reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Clippy {
    /// Whether the root holds a configuration of Clippy.
    pub(crate) config: bool,
    /// Each member directory with a configuration of Clippy below the root, and the directory of its nearest one, each
    /// relative to the root with `/`.
    pub(crate) members: Vec<(String, String)>,
}

/// Apply member overrides before sorting. Cargo breaks equal priorities by descending name for Clippy.
pub(crate) fn ordered_lints<'a>(root: &'a [Lint], member: &'a [Lint], apart: bool, clippy: bool) -> Vec<&'a Lint> {
    let mut lints: Vec<_> = root
        .iter()
        .filter(|lint| !apart && !member.iter().any(|own| own.tool == lint.tool && own.name == lint.name))
        .chain(member)
        .collect();
    lints.sort_by(|a, b| {
        a.priority.cmp(&b.priority).then_with(|| {
            if clippy {
                b.name.cmp(&a.name)
            } else {
                a.name.cmp(&b.name)
            }
        })
    });
    lints
}

impl Lowering {
    /// The lowering of a plan with no unit, with the identity of the toolchain `toolchain`: that of the run of a bundle,
    /// which builds nothing.
    pub(crate) fn none(toolchain: B3) -> Self {
        let compiler = Compiler {
            name: 0,
            selection: super::Selection::default(),
            identity: toolchain,
            facts: Vec::new(),
            files: Vec::new(),
            check_cfg: false,
            pipelined: false,
            embed_metadata: false,
            lld: false,
            lld_link: false,
            remap_cwd: false,
            builtin_llvm: false,
            backends: Vec::new(),
            nightly: false,
            release: false,
            clippy: None,
            collector: None,
        };
        Self {
            abi: Vec::new(),
            package: Vec::new(),
            runs: Vec::new(),
            run_of: Vec::new(),
            twins: Vec::new(),
            shared: Vec::new(),
            lints: Vec::new(),
            compilers: vec![compiler],
            builds: Vec::new(),
            unused_externs: Vec::new(),
            msvc_entry: false,
            once: false,
            generated: Vec::new(),
            tests: false,
            sanitizer: None,
            mode: Mode::Build,
            expands: Vec::new(),
            debugged: Vec::new(),
            clippy: None,
            deployment: Vec::new(),
            steps: Vec::new(),
            left: Vec::new(),
        }
    }

    /// The number of actions: the compile of each unit, then each run.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.package.len() + self.runs.len()
    }

    /// The index of the unit of action `index`, and whether the action runs its build script. The steps of a doc
    /// request follow the actions, and a step gives its unit as a compile does.
    #[must_use]
    pub fn unit(&self, index: usize) -> (usize, bool) {
        match index.checked_sub(self.package.len()) {
            Some(run) => match self.runs.get(run) {
                Some(&(unit, _)) => (unit.index(), true),
                None => (self.steps[run - self.runs.len()].unit.index(), false),
            },
            None => (index, false),
        }
    }

    /// The version of the package of `unit`, or `0.0.0` when its manifest gives none, as Cargo gives it.
    pub(crate) fn version(&self, unit: usize) -> String {
        let abi = &self.abi[self.package[unit] as usize];
        (abi.version.as_deref()).map_or_else(|| "0.0.0".to_owned(), ToString::to_string)
    }

    /// Writes the invocation of action `index` of the plan `units`, whose names `names` holds, into `sink`. The steps
    /// of a doc request follow the actions (`Lowering::doc`).
    pub fn lower(&self, units: &Units, names: &Interner, index: usize, sink: &mut impl Sink) {
        self.lower_with(units, names, index, None, sink);
    }

    /// A library test can take its own package's metadata while all other inputs keep their normal form.
    pub(crate) fn lower_with(
        &self,
        units: &Units,
        names: &Interner,
        index: usize,
        metadata: Option<usize>,
        sink: &mut impl Sink,
    ) {
        if let Some(step) = index.checked_sub(self.len()) {
            return self.doc(units, names, step, sink);
        }
        let mut out = Parts {
            sink,
            text: String::new(),
            after: String::new(),
        };
        match index.checked_sub(self.package.len()) {
            Some(run) => self.run(units, names, (run, false), &mut out),
            None => self.compile(units, names, index, metadata, &mut out),
        }
    }

    /// Writes into `sink` what the process of the run of action `index` gets on the private copy of its package.
    /// Its directory and its manifest are in the copy. The invocation of a run is that of [`Lowering::lower`]
    /// for each run, so one key and one text name the run.
    pub(crate) fn lower_copy(&self, units: &Units, names: &Interner, index: usize, sink: &mut impl Sink) {
        let mut out = Parts {
            sink,
            text: String::new(),
            after: String::new(),
        };
        self.run(units, names, (index - self.package.len(), true), &mut out);
    }

    /// The output directory of the run of the build script of the package of `unit`, when that run went on a private
    /// copy. `found` gives what a run discovered.
    pub(crate) fn copy(&self, unit: usize, found: impl Fn(u32) -> Option<Arc<Found>>) -> Option<Symbol> {
        let run = self.run_of[unit]?;
        found(run)?.private.then_some(Symbol::Output(run))
    }

    /// The compile of the unit at `unit`. A host library with a twin takes the settings and the ID of its twin, and keeps
    /// its own inputs: the inputs of the twin, or their twins. So it lowers to the invocation of its twin.
    fn compile(
        &self,
        units: &Units,
        names: &Interner,
        unit: usize,
        metadata: Option<usize>,
        out: &mut Parts<'_, impl Sink>,
    ) {
        let inputs = &units.units[unit].inputs;
        let u = &units.units[self.twin(unit)];
        let abi = &self.abi[self.package[unit] as usize];
        let codegen = &units.codegen[u.codegen.index()];
        if let Some(backend) = self.backend_library(units, names, unit) {
            out.sink.backend(&backend.identity, &backend.file);
        }
        self.library(u, out);
        // A case of a `ui` crate takes the crate name that trybuild gives it.
        let krate = match u.set {
            Some(_) => Cow::Borrowed(crate::exec::CASE_CRATE),
            None => crate_name(names.text(u.krate)),
        };
        let id = u.id.hex();
        let hex = id.digits(METADATA);
        let dir = names.text(u.dir);
        let incremental = self.incremental(units, names, unit);
        let clippy = self.runs_clippy(unit);
        out.program(if clippy { Symbol::Clippy } else { Symbol::Rustc }, &[]);
        // Cargo compiles a package outside the workspace from its own directory with an absolute source path.
        let copy = self.copy(unit, |run| out.sink.found(run));
        let (place, below) = package_dir(names, u, copy);
        let outside = place != Symbol::Root;
        match outside {
            true => out.dir(place, &below),
            false => out.dir(Symbol::Root, &[]),
        }
        out.option("--crate-name", &[&krate]);
        out.arg(&["--edition=", u.edition.as_str()]);
        match (outside, u.kind) {
            (true, _) => out.arg_at(&[], place, &[below[0], below[1], "/", names.text(u.path)]),
            (false, CrateKind::Ui) => out.arg_at(&[], Symbol::Root, &["/", dir, slash(dir), names.text(u.path)]),
            (false, _) => out.source(&[dir, slash(dir), names.text(u.path)]),
        }
        out.arg(&["--error-format=json"]);
        // A compile with a record reports its unused direct aliases under a level that subrosa owns. The silent mode changes
        // no exit status and prints nothing.
        let reports = self.unused_externs[unit];
        out.arg(&[
            "--json=diagnostic-rendered-ansi,artifacts,future-incompat",
            if reports { ",unused-externs-silent" } else { "" },
        ]);
        if reports {
            out.option("--force-warn", &["unused_crate_dependencies"]);
        }
        // Cargo gives a test or bench no crate type: rustc builds a binary.
        if u.harness {
            out.arg(&["--test"]);
        } else if !matches!(u.kind, CrateKind::Test | CrateKind::Bench) {
            for kind in u.crate_types.of(u.kind) {
                out.option("--crate-type", &[kind]);
            }
        }
        out.arg(&[match (self.checks(unit), u.kind) {
            (true, _) => "--emit=dep-info,metadata",
            (false, CrateKind::Lib) if !u.harness => "--emit=dep-info,metadata,link",
            (false, _) => "--emit=dep-info,link",
        }]);
        // A workspace library with declared output types can become a public file in `target/`.
        let compiler = self.compiler(u);
        if compiler.embed_metadata
            && !self.checks(unit)
            && u.kind == CrateKind::Lib
            && !u.harness
            && (!u.member() || u.crate_types.0.is_empty())
        {
            out.option("-C", &["embed-metadata=no"]);
        }
        // Cargo prefers dynamic linkage for a Rust dynamic library built as a dependency.
        if !abi.primary && !u.harness && u.crate_types.has(u.kind, "dylib") {
            out.option("-C", &["prefer-dynamic"]);
        }
        codegen_flags(
            out,
            (codegen, self.holds_debug(units, names, unit)),
            (u, self.debugged[self.twin(unit)], self.shared[self.twin(unit)]),
            self.facts(u),
        );
        if let Some(program) = codegen.linker {
            out.linker(names.text(program));
        }
        if self.mac_debug_link(units, names, unit) {
            out.arg(&["-C"]);
            out.arg_at(&["linker="], Symbol::SlotLinker, &[]);
        }
        // The default GNU host driver can select toolchain lld. A direct linker rejects these driver arguments.
        let facts = self.facts(u);
        let host = compiler.facts.first().map(|(triple, _)| *triple);
        if compiler.lld
            && linked(u)
            && !self.checks(unit)
            && host == Some(u.triple)
            && facts.has("target_os", Some("linux"))
            && facts.has("target_env", Some("gnu"))
            && codegen.linker.is_none()
            && !crate::project::link_options(codegen.flags(names))
        {
            out.arg(&["-C"]);
            out.arg_at(
                &["link-arg=-B"],
                Symbol::Sysroot,
                &["/lib/rustlib/", names.text(u.triple), "/bin/gcc-ld"],
            );
            out.option("-C", &["link-arg=-fuse-ld=lld"]);
        }
        // The default MSVC host link uses toolchain lld. Rustc resolves an explicit linker or linker interface itself.
        if self.lld_msvc(unit, u) && codegen.linker.is_none() && !crate::project::selects_linker(codegen.flags(names)) {
            out.arg(&["-C"]);
            if self.msvc_link(units, names, unit, |run| out.sink.found(run)) {
                out.arg_at(&["linker="], Symbol::Cargo, &[]);
                out.option("-C", &["link-arg=", crate::exec::MSVC_ROLE]);
                // Even with debuginfo=0, rustc requests a PDB. Its identifier binds the tool to this checkout.
                if u.role == Role::Host && !u.harness && codegen.debug == "none" && !self.debugged[self.twin(unit)] {
                    out.option("-C", &["link-arg=/DEBUG:NONE"]);
                }
            } else {
                out.arg_at(
                    &["linker="],
                    Symbol::Sysroot,
                    &["/lib/rustlib/", names.text(u.triple), "/bin/rust-lld.exe"],
                );
            }
        }
        // An MSVC linker takes the `main` of the static library of libFuzzer only when a symbol names it. So a fuzz
        // crate names it, as cargo-fuzz does.
        if u.kind == CrateKind::Fuzz && !self.checks(unit) && facts.has("target_env", Some("msvc")) {
            out.option("-C", &["link-arg=/include:main"]);
        }
        // An instrumented compile takes the flag and the cfgs that cargo-llvm-cov gives, outside `rustflags`, so no build
        // script sees them.
        if codegen.coverage {
            out.option("-C", &["instrument-coverage"]);
        }
        for &flag in &codegen.rustflags {
            out.arg(&[names.text(flag)]);
        }
        for &(feature, _) in &u.features {
            out.option("--cfg", &["feature=\"", names.text(feature), "\""]);
        }
        for &cfg in &u.cfg {
            out.option("--cfg", &[names.text(cfg)]);
        }
        if codegen.coverage {
            out.option("--cfg", &["coverage"]);
            if compiler.nightly {
                out.option("--cfg", &["coverage_nightly"]);
            }
        }
        if compiler.check_cfg {
            out.option("--check-cfg", &["cfg(docsrs,test)"]);
            for &check in &abi.checks {
                out.option("--check-cfg", &[names.text(check)]);
            }
            // A legacy `--cfg` of `[target]` reaches each crate, so each crate expects it.
            for (name, value) in crate::project::cfgs(codegen.flags(names)).filter_map(setting) {
                match value {
                    Some(value) => out.option("--check-cfg", &["cfg(", name, ", values(\"", value, "\"))"]),
                    None => out.option("--check-cfg", &["cfg(", name, ")"]),
                }
            }
        }
        out.option("-C", &["metadata=", hex]);
        if suffixed(u, abi.primary) {
            out.option("-C", &["extra-filename=-", hex]);
        }
        out.arg(&["--out-dir"]);
        out.arg_at(&[], if self.proves(u) { Symbol::Proof } else { Symbol::Out }, &[]);
        if incremental {
            out.arg(&["-C"]);
            out.arg_at(&["incremental="], Symbol::Incremental, &[]);
        }
        out.option("--target", &[names.text(u.triple)]);
        if inputs.iter().any(|input| matches!(input, Input::Link { .. })) {
            out.arg(&["-L"]);
            let unit = Id::from_index(unit).unwrap_or(Id::from_raw(u32::MAX));
            out.arg_at(&["dependency="], Symbol::Closure(unit), &[]);
        }
        for input in inputs {
            if let Input::Link { name, unit: library } = *input {
                self.file(
                    units,
                    names,
                    library.index(),
                    self.reads_metadata(units, unit) || metadata == Some(library.index()),
                    |file| {
                        out.arg(&["--extern"]);
                        out.arg_at(&[&crate_name(names.text(name)), "="], Symbol::Link(library.raw()), file);
                    },
                );
            }
        }
        if u.crate_types.has(u.kind, "proc-macro") {
            out.option("--extern", &["proc_macro"]);
        }
        if u.kind == CrateKind::Ui {
            // A compile-fail case compiles as trybuild compiles it: with no `[lints]` of its package,
            // with `dead_code` allowed and `--cfg trybuild`, and verbose, so that each type name is whole.
            out.option("--cfg", &["trybuild"]);
            out.arg(&["--verbose"]);
            out.option("-A", &["dead_code"]);
        } else if u.member() {
            self.member_levels(unit, false, out);
        } else {
            out.option("--cap-lints", &["allow"]);
        }
        // The fact collector gives each method of the backend to the LLVM backend. Its option changes only the crate hash.
        // A stable compiler takes the option for this crate alone. Each `#![feature]` of the crate still fails: an unstable
        // feature is not allowed, and a stable one is a denied lint.
        if self.collects(units, names, unit) {
            out.arg_at(&["-Zcodegen-backend="], Symbol::Collector, &[]);
            if !compiler.nightly {
                out.arg(&["-Zallow-features="]);
                out.option("-D", &["stable_features"]);
                out.var("RUSTC_BOOTSTRAP", &[&krate]);
            }
        }
        // rustc names each file below the root of a compile-fail case after the marker, which its run replaces with the
        // root, so its diagnostics name each such file as Cargo gives it, and its result serves each worktree.
        match (outside, u.kind) {
            (true, _) => {}
            (false, CrateKind::Ui) => {
                out.arg_at(&["--remap-path-prefix="], Symbol::Root, &["=", crate::exec::CASE_ROOT])
            }
            // The compile runs in the root, so both forms name each file below the root as `./<path>`.
            (false, _) if self.seeds(units, names, unit) => out.arg(&["-Zremap-cwd-prefix=."]),
            (false, _) => out.arg_at(&["--remap-path-prefix="], Symbol::Root, &["=."]),
        }
        // A fixed parent prefix keeps rustc's incremental session when a script writes a new tree.
        // Each generation has its own source name even when one compile includes files from both.
        // Each other compile gets the canonical name below `target`. Both mappings take precedence over the prefix of the
        // root.
        self.generated_prefix(unit, out);
        if let Some(run) = self.run_of[unit]
            && self.versioned_run(unit).is_none()
        {
            out.arg_at(&["--remap-path-prefix="], Symbol::Output(run), &["=target"]);
        }
        // rustc names each file of a package of the store as Cargo `trim-paths` does: `<name>-<version>/<path>` (owner,
        // 2026-12-02). A path that the package reads from a variable, such as `env!("CARGO_MANIFEST_DIR")`, and a file
        // of a git checkout outside the package keep the path of the store. The prefix comes after the run, so it wins
        // for the private copy of the package in the output directory of the run.
        if matches!(u.place, Place::Store { .. } | Place::Git { .. }) {
            let name = format!("={}-{}", names.text(u.package), self.version(unit));
            out.arg_at(&["--remap-path-prefix="], place, &[below[0], below[1], &name]);
        }
        // The debuginfo of an MSVC object names its own file (CodeView `S_OBJNAME`). It names the file only, so an
        // archive or a PDB holds no path of the slot of its worktree, and no output directory of its run.
        // rustc takes the last prefix that matches, so this one wins also when the store is in the root.
        if self.msvc_debug(units, unit) {
            out.arg_at(&["--remap-path-prefix="], Symbol::Out, &["="]);
        }
        // An object names its split debug file by the output directory of its compile and a random string of its
        // session, and rustc reuses the object in a later session. So the name goes to the
        // directory of its unit in the store, which keeps each such file. This prefix comes last, so it wins.
        if self.splits(units, names, unit) {
            out.arg_at(&["--remap-path-prefix="], Symbol::Split, &[]);
        }
        self.discovered(units, names, ((unit, inputs), true), out);
        self.crate_env(units, names, (unit, &krate, copy), PackageEnv::Compile, out);
        // Cargo gives the variable to the compile of each root package, and to no rustdoc.
        let primary = self.abi[self.package[unit] as usize].primary;
        out.sink.unkeyed("CARGO_PRIMARY_PACKAGE", primary.then_some("1"));
        if let Some(run) = self.run_of[unit] {
            self.out_dir(units, names, run, |below| {
                out.var_at("OUT_DIR", Symbol::Output(run), below)
            });
        }
        // Clippy searches for its configuration from this directory up to each parent, until it finds one.
        let dir = names.text(u.dir);
        let nearest = (self.clippy.iter().flat_map(|clippy| &clippy.members)).find(|(member, _)| member == dir);
        match (self.clippy.as_ref().filter(|_| clippy), nearest) {
            (Some(_), Some((_, config))) => out.var("CLIPPY_CONF_DIR", &[config]),
            (Some(Clippy { config: true, .. }), None) => out.var("CLIPPY_CONF_DIR", &["."]),
            (Some(Clippy { config: false, .. }), None) => {
                out.var_at("CLIPPY_CONF_DIR", Symbol::Store, &["/", crate::store::EMPTY])
            }
            (None, _) => {}
        }
        self.found_env(unit, out);
    }

    /// The planned environment of the crate of `unit`, whose crate name is `krate`. Its
    /// package is at `copy` when its build script ran on a private copy. The environment holds `CARGO`,
    /// the binaries that a test runs, its crate and package variables, the deployment target of its OS, the scratch
    /// directory of a test or bench, and its artifact variables.
    fn crate_env(
        &self,
        units: &Units,
        names: &Interner,
        (unit, krate, copy): (usize, &str, Option<Symbol>),
        reader: PackageEnv,
        out: &mut Parts<'_, impl Sink>,
    ) {
        let u = &units.units[unit];
        out.var_at("CARGO", Symbol::Cargo, &[]);
        exes(units, names, unit, out);
        // Cargo gives each binary of cargo-fuzz its name too.
        if matches!(u.kind, CrateKind::Bin | CrateKind::Example | CrateKind::Fuzz) && u.crate_types.0.is_empty() {
            out.var("CARGO_BIN_NAME", &[names.text(u.krate)]);
        } else if u.set.is_some() {
            out.var("CARGO_BIN_NAME", &[krate]);
        }
        out.var("CARGO_CRATE_NAME", &[krate]);
        self.package_env(units, names, (unit, copy), reader, out);
        // No dep-info shows the read of a deployment target, so the invocation holds it.
        let facts = self.facts(u);
        for (_, variable) in DEPLOYMENT.iter().filter(|(os, _)| facts.has("target_os", Some(os))) {
            if let Some(&(_, value)) = (self.deployment.iter()).find(|(name, _)| names.text(*name) == *variable) {
                out.var(variable, &[names.text(value)]);
            }
        }
        if matches!(u.kind, CrateKind::Test | CrateKind::Bench) {
            out.var_at("CARGO_TARGET_TMPDIR", Symbol::Scratch, &[]);
        }
        // As in Cargo, only the run of a build script gets the artifact variables of its package.
        if u.kind != CrateKind::Build {
            self.artifact_env(units, names, unit, out);
        }
    }

    /// Whether the compile of `unit` runs Clippy. A compile that makes code takes rustc, so a build after a check reuses
    /// it, and [`crate::plan::Role::Lint`] gives Clippy the crate.
    pub(crate) fn runs_clippy(&self, unit: usize) -> bool {
        self.clippy.is_some() && self.checks(unit) && self.abi[self.package[unit] as usize].clippy
    }

    /// Whether the compile of `unit` loads the fact collector: a check of a member that selects no backend.
    pub(crate) fn collects(&self, units: &Units, names: &Interner, unit: usize) -> bool {
        self.compiler(&units.units[unit]).collector.is_some()
            && self.checks(unit)
            && units.units[self.twin(unit)].member()
            && self.backend(units, names, unit).is_none()
    }

    /// Each variable that the run of the build script of the package of `unit` gave its compiles (`cargo::rustc-env`).
    fn found_env(&self, unit: usize, out: &mut Parts<'_, impl Sink>) {
        if let Some(run) = self.run_of[unit]
            && let Some(found) = out.sink.found(run)
        {
            for (name, part) in &found.env {
                out.sink.var(name, part.arg(run));
            }
        }
    }

    /// Environment supplied to binary `unit` by `sr run` and `sr test`, as Cargo supplies for `cargo run`.
    /// Includes `CARGO`, the cargo of the toolchain, compile package variables, build-script compile variables, the `OUT_DIR` of the build script of its
    /// package, and the artifact variables of its compile. A test crate also gets the binaries of its
    /// package (`CARGO_BIN_EXE_<name>`), as `cargo test` gives them. Each argument names a dynamic-library directory.
    /// Only the linked packages supply search paths. An unrelated script can finish before or after this launch.
    pub(crate) fn program(
        &self,
        units: &Units,
        names: &Interner,
        (unit, inputs): (usize, &[Input]),
        sink: &mut impl Sink,
    ) {
        let mut out = Parts {
            sink,
            text: String::new(),
            after: String::new(),
        };
        let copy = self.copy(unit, |run| out.sink.found(run));
        // `cargo run` and `cargo test` give the program the path of their cargo.
        out.var_at("CARGO", Symbol::ToolchainCargo, &[]);
        self.package_env(units, names, (unit, copy), PackageEnv::Other, &mut out);
        exes(units, names, unit, &mut out);
        self.found_env(unit, &mut out);
        if let Some(run) = self.run_of[unit] {
            self.out_dir(units, names, run, |below| {
                out.var_at("OUT_DIR", Symbol::Output(run), below)
            });
        }
        self.artifact_env(units, names, unit, &mut out);
        out.var_at("RUSTFMT", Symbol::Rustfmt, &[]);
        out.var_at("RUSTUP_TOOLCHAIN", Symbol::Sysroot, &[]);
        if self.runs.is_empty() {
            return;
        }
        for run in self.to_link(units, names, (unit, inputs)) {
            let Some(found) = out.sink.found(run) else {
                continue;
            };
            // Cargo gives a program each search path at or below `target/<profile>` (`filter_dynamic_search_path`).
            let profile = ["/", self.profile(units, run as usize - self.package.len())].concat();
            for part in found.search.iter().filter(|part| below(part, &profile)) {
                let after = part
                    .at
                    .and_then(|(at, _)| part.text.get(at as usize..))
                    .unwrap_or_default();
                out.arg_at(&[], Symbol::Output(run), &[after]);
            }
        }
    }

    /// The `rustdoc --test` of the doctests of the library `lib`, which link `lib` and each library of
    /// `inputs`, and run in the directory of its package. Its crate part is that of [`Lowering::rustdoc_crate`]: the
    /// cfgs of the compile of `lib`, also those of its build script, its `OUT_DIR`, the native search paths of each build
    /// script that the doctests link, and an extern for each library that they link. Its other variables are those of
    /// the run (`Lowering::program`). rustdoc merges the doctests of edition 2024 into one binary. A sanitized `lib`
    /// gives rustdoc its `-Zsanitizer`, which rustdoc passes to each doctest, so each doctest links it.
    pub(crate) fn doctest(
        &self,
        units: &Units,
        names: &Interner,
        (lib, inputs): (usize, &[Input]),
        sink: &mut impl Sink,
    ) {
        let mut out = Parts {
            sink,
            text: String::new(),
            after: String::new(),
        };
        let u = &units.units[lib];
        let dir = names.text(u.dir);
        // rustdoc runs at the root with the path of the source from there, as Cargo runs it, so each doctest has the name
        // that Cargo gives it. Cargo gives that path with the separator of the host (`app\src\lib.rs - f (line 3)` on
        // Windows). The doctests run in the directory of the package.
        out.program(Symbol::Rustdoc, &[]);
        out.dir(base(u), &[]);
        out.arg(&["--test"]);
        out.source(&[dir, slash(dir), names.text(u.path)]);
        out.arg(&["--test-run-directory"]);
        out.arg_at(&[], base(u), &[slash(dir), dir]);
        if let Some(sanitizer) = self.sanitizer_of(u) {
            out.arg(&["-Zsanitizer=", sanitizer.as_str()]);
        }
        // Cargo gives rustdoc the target linker. Raw rustc flags apply only to the crate compile.
        if let Some(program) = units.codegen[u.codegen.index()].linker {
            out.linker(names.text(program));
        } else if self.managed_msvc(lib, u) {
            out.arg(&["-C"]);
            out.arg_at(
                &["linker="],
                Symbol::Sysroot,
                &["/lib/rustlib/", names.text(u.triple), "/bin/rust-lld.exe"],
            );
            // A PE doctest can inspect its own header. Use the content hash in its timestamp field.
            out.option("-C", &["link-arg=/Brepro"]);
        }
        self.rustdoc_crate(units, names, (lib, inputs), true, &mut out);
    }

    /// The rustdoc of step `step` of [`Lowering::steps`]. A stored crate gets a source name relative to its package.
    /// A path dependency uses the same source name and working directory as its compile.
    /// A shared step writes into the output directory of its group,
    /// and a local step into the doc directory. Its environment is that of the compile of its unit, with no
    /// `CARGO_PRIMARY_PACKAGE`: Cargo gives rustdoc none.
    pub(crate) fn doc(&self, units: &Units, names: &Interner, step: usize, sink: &mut impl Sink) {
        let mut out = Parts {
            sink,
            text: String::new(),
            after: String::new(),
        };
        let Step {
            unit, shared, private, ..
        } = self.steps[step];
        let unit = unit.index();
        let u = &units.units[unit];
        let copy = self.copy(unit, |run| out.sink.found(run));
        out.program(Symbol::Rustdoc, &[]);
        let (place, below) = package_dir(names, u, copy);
        if place == Symbol::Root {
            out.dir(place, &[]);
            let dir = names.text(u.dir);
            out.source(&[dir, slash(dir), names.text(u.path)]);
        } else {
            out.dir(place, &below);
            if place == Symbol::ExternalRoot {
                out.arg_at(&[], place, &[below[0], below[1], "/", names.text(u.path)]);
            } else {
                out.source(&[names.text(u.path)]);
            }
        }
        self.rustdoc_crate(units, names, (unit, &u.inputs), false, &mut out);
        out.arg(&["--error-format=json"]);
        out.arg(&["--json=diagnostic-rendered-ansi"]);
        out.arg(&["-o"]);
        out.arg_at(&[], if shared { Symbol::Out } else { Symbol::Doc }, &[]);
        let id = u.id.hex();
        out.option("-C", &["metadata=", id.digits(METADATA)]);
        match u.member() {
            true => self.member_levels(unit, true, &mut out),
            false => out.option("--cap-lints", &["allow"]),
        }
        out.option("--crate-version", &[&self.version(unit)]);
        if private {
            out.arg(&["--document-private-items"]);
            // Cargo passes the flag to each binary, so the warning of a private link informs no one there.
            if u.kind == CrateKind::Bin {
                out.option("-A", &["rustdoc::private-intra-doc-links"]);
            }
        }
        self.crate_env(
            units,
            names,
            (unit, &crate_name(names.text(u.krate)), copy),
            PackageEnv::Other,
            &mut out,
        );
        self.found_env(unit, &mut out);
    }

    /// The arguments of rustdoc for the crate of `unit`, which links each library of `inputs`:
    /// its crate name, edition, crate type, target, cfgs, and check-cfgs, a search path for each library of its
    /// closure, and the search paths of the build scripts that it links. Then an extern for each library that it links,
    /// and its `OUT_DIR`. With `test`, the doctests link its own library first, and each extern names a library. Else
    /// each extern names the metadata of a library. A proc macro also takes `--extern proc_macro`.
    fn rustdoc_crate(
        &self,
        units: &Units,
        names: &Interner,
        (unit, inputs): (usize, &[Input]),
        test: bool,
        out: &mut Parts<'_, impl Sink>,
    ) {
        let u = &units.units[unit];
        let abi = &self.abi[self.package[unit] as usize];
        self.library(u, out);
        self.generated_prefix(unit, out);
        out.option("--crate-name", &[&crate_name(names.text(u.krate))]);
        out.arg(&["--edition=", u.edition.as_str()]);
        for kind in u.crate_types.of(u.kind) {
            out.option("--crate-type", &[kind]);
        }
        out.option("--target", &[names.text(u.triple)]);
        for &(feature, _) in &u.features {
            out.option("--cfg", &["feature=\"", names.text(feature), "\""]);
        }
        for &cfg in &u.cfg {
            out.option("--cfg", &[names.text(cfg)]);
        }
        if self.compiler(u).check_cfg {
            out.option("--check-cfg", &["cfg(docsrs,test)"]);
            for &check in &abi.checks {
                out.option("--check-cfg", &[names.text(check)]);
            }
        }
        for library in &units.closure(inputs) {
            out.arg(&["-L"]);
            out.arg_at(&["dependency="], Symbol::Output(library.raw()), &[]);
        }
        // The build scripts that the crate links give their search paths, and that of its package its cfgs.
        self.discovered(units, names, ((unit, inputs), false), out);
        let itself = Input::Link {
            name: u.krate,
            unit: Id::from_index(unit).unwrap_or(Id::from_raw(u32::MAX)),
        };
        for input in std::iter::once(&itself).filter(|_| test).chain(inputs) {
            if let Input::Link { name, unit: library } = *input {
                self.file(units, names, library.index(), !test, |file| {
                    out.arg(&["--extern"]);
                    out.arg_at(&[&crate_name(names.text(name)), "="], Symbol::Link(library.raw()), file);
                });
            }
        }
        if u.crate_types.has(u.kind, "proc-macro") {
            out.option("--extern", &["proc_macro"]);
        }
        if let Some(run) = self.run_of[unit] {
            self.out_dir(units, names, run, |below| {
                out.var_at("OUT_DIR", Symbol::Output(run), below)
            });
        }
    }

    /// Build-time facts for action `index`, with project `root` and `store` root.
    /// Uses version 1 and one JSON object. Invocations already hold every fact. Compiles hold crate, edition, target,
    /// and features. `-C metadata` holds each input's unit ID. A run holds the binary of its script, its package
    /// variables, `TARGET`, `HOST`, and each feature. No key of a run holds the edition, so a run gives `null`. `dir`
    /// gives the directory of the package of a unit.
    pub(crate) fn build_facts(
        &self,
        units: &Units,
        names: &Interner,
        index: usize,
        (root, dir): (&Path, &dyn Fn(usize) -> PathBuf),
    ) -> String {
        let (unit, run) = self.unit(index);
        let u = &units.units[unit];
        let triple = match index.checked_sub(self.package.len()) {
            Some(at) => units.units[self.runs[at].1.index()].triple,
            None => u.triple,
        };
        let path = |unit: usize| dir(unit).display().to_string();
        let features = |w: &mut Json, unit: &Unit| {
            let mut features: Vec<&str> = unit.features.iter().map(|&(feature, _)| names.text(feature)).collect();
            features.sort_unstable();
            w.array_start();
            features.into_iter().for_each(|feature| w.string(feature));
            w.array_end();
        };
        let optional = |w: &mut Json, value: Option<&str>| match value {
            Some(value) => w.string(value),
            None => w.null(),
        };
        let mut w = Json::new();
        w.object_start();
        w.key("version");
        w.u64(1);
        w.key("root");
        w.display(root.display());
        w.key("target_dir");
        w.display(root.join("target").display());
        w.key("package");
        w.object_start();
        w.key("name");
        w.string(names.text(u.package));
        w.key("version");
        w.string(&self.version(unit));
        w.key("manifest_dir");
        w.string(&path(unit));
        w.key("edition");
        optional(&mut w, (!run).then(|| u.edition.as_str()));
        w.key("rust_version");
        let rust_version = self.abi[self.package[unit] as usize].rust_version;
        optional(&mut w, rust_version.map(|text| names.text(text)));
        w.object_end();
        w.key("unit");
        w.object_start();
        w.key("crate");
        optional(&mut w, (!run).then(|| crate_name(names.text(u.krate))).as_deref());
        w.key("kind");
        w.string(if run { "custom-build" } else { u.kind.as_str() });
        w.key("target");
        w.string(names.text(triple));
        w.key("host");
        w.string(&self.compiler(u).facts[0].1.target);
        w.key("features");
        features(&mut w, u);
        w.object_end();
        w.key("dependencies");
        w.array_start();
        let mut links: Vec<(Cow<'_, str>, usize)> = (u.inputs.iter())
            .filter_map(|input| match *input {
                Input::Link { name, unit } => Some((crate_name(names.text(name)), unit.index())),
                _ => None,
            })
            .collect();
        links.sort();
        for (name, library) in links {
            let l = &units.units[library];
            w.object_start();
            w.key("name");
            w.string(&name);
            w.key("package");
            w.string(names.text(l.package));
            w.key("version");
            w.string(&self.version(library));
            w.key("source");
            optional(&mut w, source(names, l).as_deref());
            w.key("manifest_dir");
            w.string(&path(library));
            w.key("features");
            features(&mut w, l);
            w.object_end();
        }
        w.array_end();
        w.key("closure");
        let mut closure: Vec<String> = (units.libraries(unit).iter())
            .map(|library| {
                format!(
                    "{}@{}",
                    names.text(units.units[library.index()].package),
                    self.version(library.index())
                )
            })
            .collect();
        closure.sort_unstable();
        closure.dedup();
        w.array_start();
        closure.iter().for_each(|package| w.string(package));
        w.array_end();
        w.object_end();
        w.finish()
    }

    /// Each artifact variable names a complete file in the output directory of its producer, or that directory. The key
    /// of a compile holds the file only when the compile can read it ([`Symbol::Taken`]). Most test crates only start the
    /// file when they run, so a test crate gets a path that no edit of the producer changes ([`Symbol::File`]).
    fn artifact_env(&self, units: &Units, names: &Interner, unit: usize, out: &mut Parts<'_, impl Sink>) {
        for (name, directory, producer) in artifact_variables(units, names, &units.units[unit]) {
            let at = match &units.units[unit] {
                u if u.test_binary() => Symbol::File(producer),
                u if u.kind == CrateKind::Build => Symbol::Output(producer.raw()),
                _ => Symbol::Taken(producer.raw()),
            };
            self.file(units, names, producer.index(), false, |file| {
                let below = if directory { &[] } else { file };
                out.var_at(&name, at, below)
            });
        }
    }

    /// Discovered arguments after planned arguments for `unit`, which links `inputs`, in Cargo order.
    /// Includes `-L` for each linked run, with the paths at or below its `OUT_DIR` first. Then, for a
    /// compile that `link` names, `-l` and `-C link-arg=` of each run, and `--cfg` and `--check-cfg` of the run of its
    /// package. A doctest takes no `-l`: the library that it links names its own.
    fn discovered(
        &self,
        units: &Units,
        names: &Interner,
        ((unit, inputs), link): ((usize, &[Input]), bool),
        out: &mut Parts<'_, impl Sink>,
    ) {
        if self.runs.is_empty() {
            return;
        }
        let found: Vec<(u32, Arc<Found>)> = (self.to_link(units, names, (unit, inputs)).into_iter())
            .filter_map(|run| Some((run, out.sink.found(run)?)))
            .collect();
        // Cargo puts a path first only when it is `OUT_DIR` of its run or lies below it (`LibraryPath::new`).
        let mut search: Vec<(bool, u32, &Part)> = Vec::new();
        for (run, found) in &found {
            let mut out_dir = String::new();
            self.out_dir(units, names, *run, |parts| out_dir = parts.concat());
            search.extend(found.search.iter().map(|part| (below(part, &out_dir), *run, part)));
        }
        // The sort is stable, so each group keeps the order of the runs and of their output.
        search.sort_by_key(|&(first, ..)| !first);
        for (_, run, part) in search {
            out.arg(&["-L"]);
            out.part("", part, run);
        }
        let u = &units.units[unit];
        let package = self.package[unit];
        let crates = &self.abi[package as usize].crates;
        let libs = library(u.kind) || !crates.iter().any(|&(kind, _)| library(kind));
        for (run, found) in found.iter().filter(|_| link) {
            let own = self.package[self.runs[*run as usize - self.package.len()].0.index()] == package;
            for part in found.libs.iter().filter(|_| own && libs) {
                out.arg(&["-l"]);
                out.part("", part, *run);
            }
            // Cargo passes the `cdylib` arguments of each run that a crate links.
            for (scope, part) in &found.args {
                if (own || *scope == Scope::Cdylib) && applies(scope, u, names) {
                    out.arg(&["-C"]);
                    out.part("link-arg=", part, *run);
                }
            }
        }
        let own = self.run_of[unit].and_then(|run| found.iter().find(|(known, _)| *known == run));
        if let Some((run, found)) = own {
            for part in &found.cfgs {
                out.arg(&["--cfg"]);
                out.part("", part, *run);
            }
            for part in found.checks.iter().filter(|_| self.compiler(u).check_cfg) {
                out.arg(&["--check-cfg"]);
                out.part("", part, *run);
            }
        }
    }

    /// The backend selected by the flags of the compile that produces `unit`.
    pub(crate) fn backend<'a>(&self, units: &Units, names: &'a Interner, unit: usize) -> Option<&'a str> {
        let codegen = &units.codegen[units.units[self.twin(unit)].codegen.index()];
        crate::project::backend(codegen.flags(names))
    }

    /// The selected library of this unit, if the compiler searches the directory used by the plan.
    pub(crate) fn backend_library(&self, units: &Units, names: &Interner, unit: usize) -> Option<&super::Backend> {
        let u = &units.units[self.twin(unit)];
        let backends = &self.compiler(u).backends;
        let index = (backends.binary_search_by_key(&u.codegen.raw(), |entry| entry.0)).ok()?;
        let name = self.backend(units, names, unit)?;
        if name.contains('.') && Path::new(name).is_relative() && package_dir(names, u, None).0 != Symbol::Root {
            return None;
        }
        Some(&backends[index].1)
    }

    /// Whether the selected backend can load a library outside the compiler identity. A backend of a distribution
    /// component is a part of its compiler, as the built-in one is.
    pub(crate) fn opaque_backend(&self, units: &Units, names: &Interner, unit: usize) -> bool {
        self.backend(units, names, unit).is_some_and(|name| match name {
            "llvm" => !self.compiler(&units.units[unit]).builtin_llvm,
            _ => (self.backend_library(units, names, unit)).is_none_or(|backend| !backend.distribution),
        })
    }

    /// Whether action `index`'s compile gets search directories from run results in `found`, or directories or
    /// libraries from `rustflags`. rustc lists search directories and reads static libraries copied into output.
    /// Dep-info names neither.
    pub(crate) fn searches(
        &self,
        units: &Units,
        names: &Interner,
        index: usize,
        found: impl Fn(u32) -> Option<Arc<Found>>,
    ) -> bool {
        let (unit, run) = self.unit(index);
        if run {
            return false;
        }
        let codegen = &units.codegen[units.units[unit].codegen.index()];
        let discovered = |run| found(run).is_some_and(|found: Arc<Found>| !found.search.is_empty());
        let inputs = &units.units[unit].inputs;
        crate::project::searches(codegen.flags(names))
            || (!self.runs.is_empty() && self.to_link(units, names, (unit, inputs)).into_iter().any(discovered))
    }

    /// Runs supplying link parts to `unit`, which links `inputs`, in Cargo `to_link` order. Starts with its package,
    /// then linked libraries ordered by package name, version, and directory. Traverses depth-first, once each. A proc
    /// macro links nothing into it.
    fn to_link(&self, units: &Units, names: &Interner, (unit, inputs): (usize, &[Input])) -> Vec<u32> {
        let (mut runs, mut seen, mut stack) = (Vec::new(), FastSet::default(), vec![(unit, inputs)]);
        while let Some((next, inputs)) = stack.pop() {
            if !seen.insert(next) {
                continue;
            }
            if let Some(run) = self.run_of[next]
                && !runs.contains(&run)
            {
                runs.push(run);
            }
            let mut libraries: Vec<usize> = (inputs.iter())
                .filter_map(|input| match *input {
                    Input::Link { unit: library, .. } if units.units[library.index()].kind != CrateKind::ProcMacro => {
                        Some(library.index())
                    }
                    _ => None,
                })
                .collect();
            libraries.sort_by_key(|&library| {
                let l = &units.units[library];
                let version = self.abi[self.package[library] as usize].version.as_deref();
                (names.text(l.package), version, names.text(l.dir))
            });
            stack.extend((libraries.into_iter().rev()).map(|library| (library, &units.units[library].inputs[..])));
        }
        runs
    }

    /// Run `run`: the build script, for the context of the unit that needs it. With `private`, the run goes on the
    /// private copy of its package in its output directory ([`Lowering::lower_copy`]).
    fn run(&self, units: &Units, names: &Interner, (run, private): (usize, bool), out: &mut Parts<'_, impl Sink>) {
        let (build, consumer) = self.runs[run];
        let b = &units.units[build.index()];
        let u = &units.units[consumer.index()];
        let codegen = &units.codegen[u.codegen.index()];
        let facts = self.facts(u);
        let host = &self.compiler(u).facts[0].1;
        for library in [host, facts].into_iter().filter_map(|facts| facts.library.as_ref()) {
            out.sink.library(&library.digest);
        }
        self.file(units, names, build.index(), false, |file| {
            out.program(Symbol::Output(build.raw()), file)
        });
        let copy = private.then_some(Symbol::Out);
        let package = match units.generators.get(run) {
            Some((_, owner, task)) => {
                for word in &task.run[1..] {
                    out.arg(&[word]);
                }
                if owner.is_none() {
                    out.dir(Symbol::Root, &[]);
                } else {
                    let (place, below) = package_dir(names, u, copy);
                    out.dir(place, &below);
                }
                consumer
            }
            None => {
                let (place, below) = package_dir(names, b, copy);
                out.dir(place, &below);
                build
            }
        };
        // The environment, by name. The facts of the target come first, then each cfg of the unit that needs the run and
        // each legacy `--cfg` of `[target]`, as `rustc --print cfg` gives them with `--cfg`.
        let cfg: Vec<(&str, Option<&str>)> = (facts.cfg.iter())
            .map(|(name, value)| (name.as_str(), value.as_deref()))
            .chain(u.cfg.iter().filter_map(|&cfg| setting(names.text(cfg))))
            .chain(crate::project::cfgs(codegen.flags(names)).filter_map(setting))
            .collect();
        let mut cfg_names: Vec<&str> = Vec::new();
        for &(name, _) in &cfg {
            if !cfg_names.contains(&name) {
                cfg_names.push(name);
            }
        }
        cfg_names.sort_by(|a, b| upper(a).cmp(upper(b)));
        out.var_at("CARGO", Symbol::Cargo, &[]);
        let (mut name, mut value) = (String::new(), String::new());
        for cfg_name in cfg_names {
            variable(&mut name, "CARGO_CFG_", cfg_name);
            value.clear();
            let values = (cfg.iter()).filter(|&&(name, _)| name == cfg_name);
            for (index, text) in values.filter_map(|&(_, value)| value).enumerate() {
                if index > 0 {
                    value.push(',');
                }
                value.push_str(text);
            }
            out.var(&name, &[&value]);
        }
        value.clear();
        for (index, &flag) in codegen.rustflags.iter().enumerate() {
            if index > 0 {
                value.push('\u{1f}');
            }
            value.push_str(names.text(flag));
        }
        out.var("CARGO_ENCODED_RUSTFLAGS", &[&value]);
        let mut features: Vec<&str> = b.features.iter().map(|&(feature, _)| names.text(feature)).collect();
        features.sort_by(|a, b| upper(a).cmp(upper(b)));
        for feature in features {
            variable(&mut name, "CARGO_FEATURE_", feature);
            out.var(&name, &["1"]);
        }
        self.package_env(units, names, (package.index(), copy), PackageEnv::Script, out);
        self.artifact_env(units, names, build.index(), out);
        for (source, file) in units.files_of((build, consumer)) {
            let (base, [prefix, dir]) = package_dir(names, &units.units[source.index()], None);
            variable(&mut name, "RUST_DEP_FILE_", &file.name);
            out.var_at(&name, base, &[prefix, dir, "/", &file.path]);
        }
        // The `cc` crate (1.4.3 and later) gives each C and C++ compile the remaps of Cargo `trim-paths` from these
        // variables. So a native library of a build script names each file of the store from the store, as rustc does. The
        // launch adds the output directory of each run, which no key holds.
        out.var_at("CARGO_TRIM_PATHS_REMAP", Symbol::Store, &["/="]);
        out.var("CARGO_TRIM_PATHS_SCOPE", &["object"]);
        out.var("DEBUG", &[if codegen.debug == "none" { "false" } else { "true" }]);
        self.metadata(units, names, run, out);
        out.var("HOST", &[&host.target]);
        out.var_at("NUM_JOBS", Symbol::Jobs, &[]);
        out.var("OPT_LEVEL", &[codegen.opt_level]);
        let action = u32::try_from(self.package.len() + run).unwrap_or(u32::MAX);
        self.out_dir(units, names, action, |below| out.var_at("OUT_DIR", Symbol::Out, below));
        out.var("PROFILE", &[self.profile(units, run)]);
        out.var_at("RUSTC", Symbol::Rustc, &[]);
        if let Some(program) = codegen.linker {
            out.sink
                .var("RUSTC_LINKER", linker_value(&mut out.text, "", names.text(program)));
        }
        out.var_at("RUSTDOC", Symbol::Rustdoc, &[]);
        out.var_at("RUSTFMT", Symbol::Rustfmt, &[]);
        out.var_at("RUSTUP_TOOLCHAIN", Symbol::Sysroot, &[]);
        out.var("TARGET", &[names.text(u.triple)]);
    }

    /// `PROFILE` of the run `run`: `release` or `debug`, as Cargo gives it for a built-in profile.
    fn profile(&self, units: &Units, run: usize) -> &'static str {
        let consumer = &units.units[self.runs[run].1.index()];
        match self.compiler(consumer).release {
            true => "release",
            false => "debug",
        }
    }

    /// `OUT_DIR` of the run of action `run`, below the output directory of that run. `write` gets
    /// its parts, which start with `/`. The place has the depth of Cargo's `target/<profile>/build/<package>-<hash>/out`.
    /// So a build script that walks up from `OUT_DIR` stays in the output directory of its run. `<profile>` is the value
    /// of `PROFILE`. `<hash>` is the `-C metadata` of the compile of the build script.
    pub(crate) fn out_dir(&self, units: &Units, names: &Interner, run: u32, write: impl FnOnce(&[&str])) {
        let run = run as usize - self.package.len();
        let b = &units.units[self.runs[run].0.index()];
        let id = b.id.hex();
        let package = names.text(b.package);
        write(&[
            "/",
            self.profile(units, run),
            "/build/",
            package,
            "-",
            id.digits(METADATA),
            "/out",
        ]);
    }

    /// `DEP_<LINKS>_<KEY>` of run `run`: the metadata of each run with `links` that it needs,
    /// by name. A later value of a name replaces an earlier one, as in Cargo.
    fn metadata(&self, units: &Units, names: &Interner, run: usize, out: &mut Parts<'_, impl Sink>) {
        let mut vars: Vec<(String, u32, Arc<Found>, usize)> = Vec::new();
        let needs = self.needs(units, self.package.len() + run);
        for need in needs.into_iter().filter(|need| need.artifact == Artifact::Run) {
            let build = self.runs[need.action as usize - self.package.len()].0;
            let links = self.abi[self.package[build.index()] as usize].links;
            let (Some(links), Some(found)) = (links, out.sink.found(need.action)) else {
                continue;
            };
            for (at, (key, _)) in found.metadata.iter().enumerate() {
                let mut name = String::new();
                variable(&mut name, "DEP_", names.text(links));
                name.push('_');
                name.extend(upper(key));
                vars.retain(|(known, ..)| *known != name);
                vars.push((name, need.action, Arc::clone(&found), at));
            }
        }
        vars.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, action, found, at) in &vars {
            out.sink.var(name, found.metadata[*at].1.arg(*action));
        }
    }

    /// How the linker of action `index` lists the files that it read, when the action links. A
    /// static library links nothing.
    pub(crate) fn listing(&self, units: &Units, index: usize) -> Option<Listing> {
        let (unit, run) = self.unit(index);
        let u = &units.units[unit];
        if run
            || self.checks(unit)
            || !linked(u)
            || !u.harness
                && u.crate_types
                    .of(u.kind)
                    .all(|kind| matches!(kind, "lib" | "rlib" | "staticlib"))
        {
            return None;
        }
        let facts = self.facts(u);
        let traced = facts.has("target_os", Some("linux"))
            || facts.has("target_vendor", Some("apple"))
            || facts.has("target_env", Some("msvc"));
        Some(if traced { Listing::Traced } else { Listing::None })
    }

    /// Whether `unit` builds for macOS. Links use Xcode `clang`. Build scripts receive Xcode tools for their target.
    pub(crate) fn macos(&self, unit: &Unit) -> bool {
        self.facts(unit).has("target_os", Some("macos"))
    }

    /// Whether the link of `unit` is an MSVC link on the host that takes the lld of the toolchain.
    fn lld_msvc(&self, unit: usize, u: &Unit) -> bool {
        linked(u) && self.managed_msvc(unit, u)
    }

    /// Whether the compile of `unit` targets the host MSVC toolchain with managed lld.
    fn managed_msvc(&self, unit: usize, u: &Unit) -> bool {
        let compiler = self.compiler(u);
        let host = compiler.facts.first().map(|(triple, _)| *triple);
        compiler.lld_link
            && !self.checks(unit)
            && host == Some(u.triple)
            && self.facts(u).has("target_env", Some("msvc"))
    }

    /// Whether action `index` uses the stable managed MSVC entry. Explicit link policy keeps its existing linker.
    pub(crate) fn msvc_link(
        &self,
        units: &Units,
        names: &Interner,
        index: usize,
        found: impl Fn(u32) -> Option<Arc<Found>>,
    ) -> bool {
        let (unit, run) = self.unit(index);
        if !self.msvc_entry || run || !self.lld_msvc(unit, &units.units[unit]) {
            return false;
        }
        let codegen = &units.codegen[units.units[unit].codegen.index()];
        codegen.linker.is_none()
            && codegen.split_debuginfo.is_none()
            && !crate::project::custom_msvc_link(codegen.flags(names))
            && self
                .to_link(units, names, (unit, &units.units[unit].inputs))
                .into_iter()
                .all(|run| found(run).is_none_or(|found| found.args.is_empty()))
    }

    /// The private archive name when an incremental compile emits a Rust archive.
    pub(crate) fn rust_archive(&self, units: &Units, names: &Interner, index: usize) -> Option<String> {
        let (unit, run) = self.unit(index);
        let u = &units.units[unit];
        let archive = !run
            && !u.harness
            && !self.checks(unit)
            && !self.proves(u)
            && u.crate_types.rust_archive(u.kind)
            && self.incremental(units, names, unit);
        archive.then(|| {
            let mut name = String::new();
            let u = &units.units[self.twin(unit)];
            let primary = self.abi[self.package[unit] as usize].primary;
            file_name(names, u, ("lib", ".rlib"), primary, |parts| name = parts[1..].concat());
            name
        })
    }

    /// The script whose directory the unit can embed in its own source names.
    pub(crate) fn versioned_run(&self, unit: usize) -> Option<u32> {
        let &(own, _) = self.generated.get(unit)?;
        own.then(|| self.run_of[unit]).flatten()
    }

    /// Rustc needs an unambiguous reverse mapping to display a generated line from a dependency.
    /// A prefix below `target` would overlap the canonical mapping of a different script.
    fn generated_prefix(&self, unit: usize, out: &mut Parts<'_, impl Sink>) {
        if self.generated.get(unit).is_some_and(|&(_, mapped)| mapped) {
            out.arg_at(&["--remap-path-prefix="], Symbol::Store, &["/out=", GENERATED_PREFIX]);
        }
    }

    /// Whether the compile of `unit` is incremental: a first-party unit in a profile based on `dev` or
    /// `test`, including a first-party host library. A backend with unverified loader inputs gets no slot.
    /// A compile-fail case has no slot, as trybuild sets
    /// `CARGO_INCREMENTAL=0`. An incremental compile gives each span the item that holds it, so rustc can
    /// give a label of a case as a note of its own. No unit of a request that builds once is incremental
    /// (`Request::once`).
    pub(crate) fn incremental(&self, units: &Units, names: &Interner, unit: usize) -> bool {
        let u = &units.units[self.twin(unit)];
        !self.compiler(u).release
            && !self.once
            && u.member()
            && (u.role == Role::Target || u.kind == CrateKind::Lib)
            && u.kind != CrateKind::Ui
            && (!self.opaque_backend(units, names, unit)
                || cfg!(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))
                    && self.backend_library(units, names, unit).is_some())
    }

    /// Whether the link of `u` only proves that it links: an example that `sr test` builds, as `cargo test` builds it.
    /// It links into a directory of its output directory, which goes before the seal, so its result keeps no binary
    /// ([`Symbol::Proof`]). A later `sr run --example` links it again.
    pub(crate) fn proves(&self, u: &Unit) -> bool {
        self.tests && u.kind == CrateKind::Example && !u.harness
    }

    /// Only incremental compiles use a slot. A cache hit needs no output paths or driver digest.
    pub(crate) fn slot_unit(&self, units: &Units, names: &Interner, index: usize) -> Option<usize> {
        let (unit, run) = self.unit(index);
        (!run && self.incremental(units, names, unit)).then_some(unit)
    }

    /// The slot of action `index`. A host library with a twin builds in the slot of its twin.
    pub(crate) fn slot(&self, units: &Units, names: &Interner, index: usize) -> Option<SlotPlan> {
        let unit = self.slot_unit(units, names, index)?;
        let u = &units.units[self.twin(unit)];
        let clippy = self.runs_clippy(unit);
        let (mode, libraries) = match self.checks(unit) {
            true if clippy => ("clippy", false),
            true => ("check", false),
            false => ("build", self.libraries_in_slot(u)),
        };
        Some(SlotPlan {
            unit: if let Some(driver) = &self.compiler(u).clippy.filter(|_| clippy) {
                let mut key = crate::digest::Encoder::new(crate::digest::Domain::Fingerprint);
                key.str("clippy slot");
                key.digest(&u.id);
                key.digest(driver);
                key.finish()
            } else {
                u.id
            },
            mode,
            through: self.through_link(units, names, unit),
            libraries,
            seed: self.seeds(units, names, unit),
            split: self.splits(units, names, unit),
        })
    }

    /// Whether the compiler can load a snapshot from a different worktree. The option of the remap needs a nightly, or
    /// the permission that a stable compiler has for the fact collector.
    /// rustc prefers that option to each `--remap-path-prefix`. With a store below the root, it thus renames the files
    /// of a build script, so a compile with no slot takes the prefix of the root.
    /// A native MSVC slot supplies the same relative spelling for its output and its CodeView remap.
    /// Only a link needs the managed entry, so the compile of a library has one invocation under each entry program.
    /// A Linux split debug object keeps its original name in the store.
    pub(crate) fn seeds(&self, units: &Units, names: &Interner, unit: usize) -> bool {
        let u = &units.units[self.twin(unit)];
        self.incremental(units, names, unit)
            && (self.compiler(u).remap_cwd || self.collects(units, names, unit))
            && (!self.msvc_debug(units, unit) || (self.msvc_entry || !linked(u)) && self.managed_msvc(unit, u))
    }

    /// Whether this compile emits MSVC debug records that name its output. A check emits none.
    pub(crate) fn msvc_debug(&self, units: &Units, unit: usize) -> bool {
        let u = &units.units[self.twin(unit)];
        !self.checks(unit)
            && units.codegen[u.codegen.index()].debug != "none"
            && self.facts(u).has("target_env", Some("msvc"))
    }

    /// Whether the store keeps the split debug files of the incremental compile of `unit`: a Linux compile with debug
    /// information that writes objects and keeps its output. Each object names its `.dwo` file by a random string of
    /// the session that compiled it. A later session reuses the object and writes a new output directory, which holds
    /// the file under a new string only. So each name goes to the one directory of the unit in
    /// the store ([`Symbol::Split`]), which keeps a link of each file. Else each binary holds the debug information of
    /// each member.
    pub(crate) fn splits(&self, units: &Units, names: &Interner, unit: usize) -> bool {
        let u = &units.units[self.twin(unit)];
        self.incremental(units, names, unit)
            && !self.checks(unit)
            && !self.proves(u)
            && !self.holds_debug(units, names, unit)
            && units.codegen[u.codegen.index()].debug != "none"
            && self.facts(u).has("target_os", Some("linux"))
    }

    /// Whether an incremental compile can use its stable output link. A Mac entry resolves
    /// its object paths before linking. Explicit link or split-debug options keep the user's output policy.
    fn through_link(&self, units: &Units, names: &Interner, unit: usize) -> bool {
        let u = &units.units[unit];
        let facts = self.facts(u);
        if facts.has("target_os", Some("linux"))
            || facts.has("target_env", Some("msvc"))
            || (facts.has("target_vendor", Some("apple")) && !linked(u))
        {
            return true;
        }
        if !cfg!(target_os = "macos") || !facts.has("target_os", Some("macos")) {
            return false;
        }
        let codegen = &units.codegen[u.codegen.index()];
        codegen.linker.is_none()
            && codegen.split_debuginfo.is_none()
            && !crate::project::custom_link(codegen.flags(names))
    }

    /// Whether action `index` writes code with debug information outside a slot, which names the output directory of its
    /// run. An Apple link names its objects in its debug map, and ld64 derives `LC_UUID` from that map also when rustc
    /// strips it. Each Linux object names its `.dwo` file, unless it holds its debug data ([`Lowering::holds_debug`]).
    pub(crate) fn names_its_directory(&self, units: &Units, names: &Interner, index: usize) -> bool {
        let (unit, run) = self.unit(index);
        let u = &units.units[unit];
        let facts = self.facts(u);
        !run && !self.checks(unit)
            && !self.incremental(units, names, unit)
            && units.codegen[u.codegen.index()].debug != "none"
            && (linked(u) && facts.has("target_vendor", Some("apple"))
                || facts.has("target_os", Some("linux")) && !self.holds_debug(units, names, unit))
    }

    /// Whether the output of action `index` names the output directory of action `library`: the debug map of an Apple
    /// link names each object with debug information in the archive of its library.
    pub(crate) fn names_library(&self, units: &Units, index: usize, library: usize) -> bool {
        let ((unit, run), (library, script)) = (self.unit(index), self.unit(library));
        let (u, library) = (&units.units[unit], &units.units[library]);
        !run && !self.checks(unit)
            && linked(u)
            && self.facts(u).has("target_vendor", Some("apple"))
            && !script
            && !linked(library)
            && units.codegen[library.codegen.index()].debug != "none"
    }

    /// Whether the compile of `unit` holds its debug data itself, so it names no file of the store: a compile with
    /// code of a request that builds once ([`Lowering::once`]), or a Linux one with another backend than LLVM, which
    /// alone writes `.dwo` files. A check keeps the layout of a developer build, so `sr
    /// check --all-contexts` shares each check with `sr check`. An explicit `split-debuginfo` of the profile keeps its
    /// layout, and its link takes no strip, which deletes the debug data of a Mac link that does not pack it.
    pub(crate) fn holds_debug(&self, units: &Units, names: &Interner, unit: usize) -> bool {
        let u = &units.units[self.twin(unit)];
        let codegen = &units.codegen[u.codegen.index()];
        let whole = || self.backend(units, names, unit).is_some_and(|name| name != "llvm");
        (self.once || self.facts(u).has("target_os", Some("linux")) && whole())
            && !self.checks(unit)
            && codegen.split_debuginfo.is_none()
            && crate::project::split_debug(codegen.flags(names)).0.is_none()
    }

    /// Whether action `index` needs immutable object names in its Mac debug map.
    pub(crate) fn mac_debug_link(&self, units: &Units, names: &Interner, index: usize) -> bool {
        if !cfg!(target_os = "macos") {
            return false;
        }
        let (unit, run) = self.unit(index);
        let u = &units.units[unit];
        !run && self.incremental(units, names, unit)
            && self.macos(u)
            && self.listing(units, index) == Some(Listing::Traced)
            && units.codegen[u.codegen.index()].debug != "none"
            && self.through_link(units, names, unit)
    }

    /// Whether incremental unit `u` reads all closure libraries through slot hard links. For linked ELF
    /// crates, rustc adds `.debug_gdb_scripts` to every codegen unit. That data uses the paths of libraries the crate
    /// reads. A library in a new output directory would make each codegen unit red.
    fn libraries_in_slot(&self, u: &Unit) -> bool {
        linked(u) && self.facts(u).has("target_os", Some("linux"))
    }

    /// Whether the compile of `unit` stops at metadata. Artifact needs require complete code, also in check mode.
    pub(crate) fn checks(&self, unit: usize) -> bool {
        !self.builds[unit]
    }

    /// Whether the compile of `unit` reads only the metadata of the libraries that it does not link: a library, or a
    /// unit that only checks.
    pub(crate) fn reads_metadata(&self, units: &Units, unit: usize) -> bool {
        self.checks(unit) || !linked(&units.units[unit])
    }

    fn facts(&self, unit: &Unit) -> &Facts {
        self.target_facts(unit).expect("each unit has its target facts")
    }

    /// The standard library that the compile of `unit` reads. The plan knows no library that a build makes from source,
    /// so the ID of the unit does not hold it.
    fn library(&self, unit: &Unit, out: &mut Parts<'_, impl Sink>) {
        if let Some(library) = &self.facts(unit).library {
            out.sink.library(&library.digest);
        }
    }

    /// The facts of this unit's target and role. A saved action can supply facts only for a matching unit.
    pub(crate) fn target_facts(&self, unit: &Unit) -> Option<&Facts> {
        let sanitizer = self.sanitizer_of(unit);
        let compiler = (self.compilers.iter()).find(|compiler| compiler.name == unit.compiler)?;
        (compiler.facts.iter())
            .find_map(|(triple, facts)| (*triple == unit.triple && facts.sanitizer == sanitizer).then_some(facts))
    }

    /// The index in `compilers` of the compiler of `unit`.
    pub(crate) fn compiler_at(&self, unit: &Unit) -> usize {
        (self.compilers.iter())
            .position(|compiler| compiler.name == unit.compiler)
            .expect("the plan holds the compiler of each unit")
    }

    /// The compiler of `unit`.
    pub(crate) fn compiler(&self, unit: &Unit) -> &Compiler {
        &self.compilers[self.compiler_at(unit)]
    }

    /// Whether one compiler builds `a` and `b`. Two lock domains can name one compiler, or only a profile.
    pub(crate) fn one_compiler(&self, a: &Unit, b: &Unit) -> bool {
        self.compiler(a).identity == self.compiler(b).identity
    }

    /// The facts of each target of the plan, for each compiler.
    pub(crate) fn targets(&self) -> impl Iterator<Item = &(Sym, Facts)> {
        self.compilers.iter().flat_map(|compiler| &compiler.facts)
    }

    /// The sanitizer of the facts of `unit`: that of the request for the target role, and none for the host role or for
    /// a custom toolchain, as in the walk of the plan.
    pub(crate) fn sanitizer_of(&self, unit: &Unit) -> Option<Sanitizer> {
        let takes = |_: &Sanitizer| unit.role == Role::Target && self.compiler(unit).selection.custom.is_none();
        self.sanitizer.filter(takes)
    }

    /// The variables of the package of the unit at `unit`, by name. A run also takes the
    /// `links` of its package. `copy` names the output directory that holds the private copy of the package
    /// ([`package_dir`]).
    fn package_env<S: Sink>(
        &self,
        units: &Units,
        names: &Interner,
        (unit, copy): (usize, Option<Symbol>),
        reader: PackageEnv,
        out: &mut Parts<'_, S>,
    ) {
        let u = &units.units[unit];
        let abi = &self.abi[self.package[unit] as usize];
        let (place, [slash, dir]) = package_dir(names, u, copy);
        let manifest = if u.member() { crate::MANIFEST } else { "Cargo.toml" };
        // A case of a `ui` crate builds as the package of the project of trybuild.
        let case = u.set.is_some();
        let optional = |value: Option<Sym>| value.filter(|_| !case).map_or("", |value| names.text(value));
        let package = names.text(u.package);
        let (at, manifest_dir, manifest_path) = match case {
            true => (
                Symbol::Root,
                vec!["/", crate::exec::PROJECT, "/", package],
                vec!["/", crate::exec::PROJECT, "/", package, "/Cargo.toml"],
            ),
            false => (place, vec![slash, dir], vec![slash, dir, "/", manifest]),
        };
        out.var_at("CARGO_MANIFEST_DIR", at, &manifest_dir);
        if reader == PackageEnv::Script
            && let Some(links) = abi.links
        {
            out.var("CARGO_MANIFEST_LINKS", &[names.text(links)]);
        }
        out.var_at("CARGO_MANIFEST_PATH", at, &manifest_path);
        out.var("CARGO_PKG_AUTHORS", &[]);
        // rustc records reads of these variables by `env!` and `option_env!` in dep-info.
        // Other readers can use them without leaving that evidence.
        let tracked = reader == PackageEnv::Compile && !self.runs_clippy(unit) && !self.processes(units, names, unit);
        let metadata = |out: &mut Parts<'_, S>, name: &str, field| {
            let value = optional(field);
            if tracked {
                out.sink.unkeyed(name, Some(value));
            } else {
                out.var(name, &[value]);
            }
        };
        metadata(out, "CARGO_PKG_DESCRIPTION", abi.description);
        metadata(out, "CARGO_PKG_HOMEPAGE", abi.homepage);
        metadata(out, "CARGO_PKG_LICENSE", abi.license);
        metadata(out, "CARGO_PKG_LICENSE_FILE", abi.license_file);
        out.var("CARGO_PKG_NAME", &[package, if case { "-tests" } else { "" }]);
        metadata(out, "CARGO_PKG_README", abi.readme);
        metadata(out, "CARGO_PKG_REPOSITORY", abi.repository);
        out.var("CARGO_PKG_RUST_VERSION", &[optional(abi.rust_version)]);
        match abi.version.as_deref().filter(|_| !case) {
            Some(version) => {
                out.var_fmt("CARGO_PKG_VERSION", format_args!("{version}"));
                out.var_fmt("CARGO_PKG_VERSION_MAJOR", format_args!("{}", version.major));
                out.var_fmt("CARGO_PKG_VERSION_MINOR", format_args!("{}", version.minor));
                out.var_fmt("CARGO_PKG_VERSION_PATCH", format_args!("{}", version.patch));
                out.var("CARGO_PKG_VERSION_PRE", &[version.pre.as_str()]);
            }
            None => {
                out.var("CARGO_PKG_VERSION", &["0.0.0"]);
                out.var("CARGO_PKG_VERSION_MAJOR", &["0"]);
                out.var("CARGO_PKG_VERSION_MINOR", &["0"]);
                out.var("CARGO_PKG_VERSION_PATCH", &["0"]);
                out.var("CARGO_PKG_VERSION_PRE", &[]);
            }
        }
    }

    /// Clippy must see the project levels before it applies source overrides and the warnings group.
    /// Other compilers leave project denials to the severity query.
    fn member_levels(&self, unit: usize, rustdoc: bool, out: &mut Parts<'_, impl Sink>) {
        let clippy = !rustdoc && self.runs_clippy(unit);
        let lints = self.member_lints(unit, rustdoc);
        // A later severity query cannot reconstruct which warnings survived a compiler limit.
        let exact = clippy || lints.iter().any(|lint| lint.limit());
        for lint in lints {
            if lint.cap() {
                out.option("--cap-lints", &[lint.level]);
                continue;
            }
            if !exact && lint.tool.is_none() && lint.name == "warnings" && matches!(lint.level, "warn" | "deny") {
                continue;
            }
            let level = match lint.level {
                "allow" => "--allow=",
                "forbid" => "--forbid=",
                "deny" if exact => "--deny=",
                "force-warn" => "--force-warn=",
                _ => "--warn=",
            };
            match lint.tool {
                Some(tool) => out.arg(&[level, tool, "::", &lint.name]),
                None => out.arg(&[level, &lint.name]),
            }
        }
    }

    /// Use root lints and same-name member overrides. Cargo breaks priority ties by descending name for Clippy. Each
    /// driver takes the lints of rustc and its own. rustc ignores those of Clippy, so a change of one compiles nothing
    /// again. subrosa owns `unused_crate_dependencies`, so its level sets only the check of each package. A compile with
    /// no record, and each run of rustdoc, leaves that level out too. With one, `--force-warn` comes first and wins.
    fn member_lints(&self, unit: usize, rustdoc: bool) -> Vec<&Lint> {
        let abi = &self.abi[self.package[unit] as usize];
        let clippy = !rustdoc && self.runs_clippy(unit);
        let mut lints = ordered_lints(&self.lints, &abi.lints, abi.apart, clippy);
        lints.retain(|lint| match lint.tool {
            None => !rustdoc && self.unused_externs[unit] || lint.name.replace('-', "_") != crate::format::rustc::OWNED,
            Some("clippy") => clippy,
            Some(_) => rustdoc,
        });
        lints
    }

    /// Whether rustc or rustdoc groups can affect the severity query.
    pub(crate) fn denies_lints(&self) -> bool {
        (self.lints.iter())
            .chain(self.abi.iter().flat_map(|abi| &abi.lints))
            .filter(|lint| match lint.tool {
                None => true,
                Some("rustdoc") => !self.steps.is_empty(),
                Some(_) => false,
            })
            .any(|lint| lint.name != "warnings" && lint.level == "deny")
    }

    /// The severity of each compile and each step of a member that denies a warning, by action, from the settings of its
    /// invocation in their order. A step follows the actions ([`Lowering::unit`]). `groups` holds, for each
    /// compiler, the table of lint groups of `rustc -W help`, and of `rustdoc -W help` for the steps. rustc and rustdoc
    /// enforce `forbid` themselves.
    pub(crate) fn severity(&self, units: &Units, names: &Interner, groups: &[String]) -> Vec<(u32, Lints)> {
        let mut severity = Vec::new();
        let clippy = (units.units.iter().enumerate()).filter(|(unit, _)| self.runs_clippy(*unit));
        let clippy: Vec<&Unit> = clippy.map(|(_, unit)| unit).collect();
        for action in 0..self.len() + self.steps.len() {
            let (unit, run) = self.unit(action);
            let rustdoc = action >= self.len();
            if run || !units.units[unit].member() || !rustdoc && self.runs_clippy(unit) {
                continue;
            }
            let own = &units.units[unit];
            let mut lints = Lints {
                elsewhere: clippy.iter().any(|other| units.same_crate(own, other)),
                ..Lints::default()
            };
            if lints.elsewhere {
                severity.push((u32::try_from(action).unwrap_or(u32::MAX), lints));
                continue;
            }
            let mut deny = FastSet::default();
            let policy = self.member_lints(unit, rustdoc);
            if policy.iter().any(|lint| lint.limit()) {
                continue;
            }
            for lint in policy {
                let denied = lint.level == "deny";
                if lint.tool.is_none() && lint.name == "warnings" {
                    lints.warnings = denied;
                    continue;
                }
                // The table names a group with `-`. A diagnostic names its lint with `_`, after its tool.
                let name = match lint.tool {
                    Some(tool) => format!("{tool}::{}", lint.name.replace('_', "-")),
                    None => lint.name.replace('_', "-"),
                };
                let members = (groups[self.compiler_at(own)].lines())
                    .filter_map(|line| line.trim().split_once(char::is_whitespace))
                    .find_map(|(group, members)| (group == name).then_some(members))
                    .unwrap_or(&name);
                for member in members.split(',').map(|member| member.trim().replace('-', "_")) {
                    if denied {
                        deny.insert(member);
                    } else {
                        deny.remove(&member);
                    }
                }
            }
            if lints.warnings || !deny.is_empty() {
                lints.krate = names.text(units.units[unit].krate).to_owned();
                lints.deny = deny.into_iter().collect();
                lints.deny.sort_unstable();
                severity.push((u32::try_from(action).unwrap_or(u32::MAX), lints));
            }
        }
        severity
    }

    /// The unit whose compile lowering writes for the unit at `unit`: its twin, else itself.
    pub(crate) fn twin(&self, unit: usize) -> usize {
        self.twins[unit].map_or(unit, |twin| twin as usize)
    }

    /// Gives `write` each file that a consumer can read. A compile that links a stub needs its separate metadata.
    /// A linker can select either product of a Rust library that emits both an archive and a dynamic library.
    pub(crate) fn file(
        &self,
        units: &Units,
        names: &Interner,
        library: usize,
        metadata: bool,
        mut write: impl FnMut(&[&str]),
    ) {
        let primary = self.abi[self.package[library] as usize].primary;
        let library = &units.units[self.twin(library)];
        let mut emit =
            |prefix: &str, extension: &str| file_name(names, library, (prefix, extension), primary, &mut write);
        if library.kind == CrateKind::Lib && !library.harness {
            if metadata || self.compiler(library).embed_metadata {
                emit("lib", ".rmeta");
            }
            if metadata {
                return;
            }
            if library.crate_types.rust_archive(library.kind) {
                emit("lib", ".rlib");
            }
            if !library.crate_types.has(library.kind, "dylib") {
                return;
            }
        }
        let (prefix, extension) = if let Some((_, _, (prefix, extension))) = (self.compiler(library).files.iter())
            .find(|(triple, kind, _)| *triple == library.triple && *kind == library.kind)
        {
            (prefix.as_str(), extension.as_str())
        } else if library.kind == CrateKind::ProcMacro || library.crate_types.has(library.kind, "dylib") {
            let host = self.facts(library);
            if host.has("target_os", Some("windows")) {
                ("", ".dll")
            } else if host.has("target_vendor", Some("apple")) {
                ("lib", ".dylib")
            } else {
                ("lib", ".so")
            }
        } else if !library.crate_types.rust_archive(library.kind) {
            (
                "",
                if self.facts(library).has("target_os", Some("windows")) {
                    ".exe"
                } else {
                    ""
                },
            )
        } else if metadata {
            ("lib", ".rmeta")
        } else {
            ("lib", ".rlib")
        };
        emit(prefix, extension);
    }

    /// The basename of a public executable.
    pub(crate) fn exe(&self, units: &Units, names: &Interner, unit: usize) -> String {
        let mut name = String::new();
        self.file(units, names, unit, false, |parts| name = parts[1..].concat());
        final_name(names, &units.units[unit], &name, true)
    }
}

/// The `target/` name for output file `name` of `u`: its store name. The main file of a
/// binary, an example, or a fuzz crate takes the name of its crate as declared, with `-`. A fuzz binary drops the
/// `-<hex>` of its store name. A public proc macro and its companion files also drop that suffix.
pub(crate) fn final_name(names: &Interner, u: &Unit, name: &str, main: bool) -> String {
    let krate = names.text(u.krate);
    // The debugger finds a packed DWARF file by appending `.dwp` to the public binary name.
    match (main || name.ends_with(".dwp"), u.kind) {
        (true, CrateKind::Bin | CrateKind::Example) if u.crate_types.0.is_empty() => {
            name.replacen(&*crate_name(krate), krate, 1)
        }
        (_, CrateKind::ProcMacro | CrateKind::Lib) => {
            name.replacen(&format!("-{}", u.id.hex().digits(METADATA)), "", 1)
        }
        (true, CrateKind::Fuzz) => name.replacen(
            &format!("{}-{}", crate_name(krate), u.id.hex().digits(METADATA)),
            krate,
            1,
        ),
        _ => name.to_owned(),
    }
}

/// The hex digits of `-C metadata` and `-C extra-filename`: the first 8 bytes of the unit ID.
const METADATA: usize = 16;

/// A sink, and the two buffers that join the parts of an argument or a value.
struct Parts<'s, S> {
    sink: &'s mut S,
    text: String,
    after: String,
}

impl<S: Sink> Parts<'_, S> {
    /// Gives rustc or rustdoc the configured target linker before any raw compiler flags.
    fn linker(&mut self, program: &str) {
        self.arg(&["-C"]);
        self.sink.arg(linker_value(&mut self.text, "linker=", program));
    }

    /// The program: the value of `at`, then the join of `after`.
    fn program(&mut self, at: Symbol, after: &[&str]) {
        let after = join(&mut self.after, after);
        self.sink.program(Arg::At { before: "", at, after });
    }

    /// The working directory: the value of `at`, then the join of `after`.
    fn dir(&mut self, at: Symbol, after: &[&str]) {
        let after = join(&mut self.after, after);
        self.sink.dir(Arg::At { before: "", at, after });
    }

    /// An argument: the join of `parts`.
    fn arg(&mut self, parts: &[&str]) {
        let text = join(&mut self.text, parts);
        self.sink.arg(Arg::Text(text));
    }

    /// A relative crate root. Cargo uses host separators, which `file!()` and rustdoc preserve.
    fn source(&mut self, parts: &[&str]) {
        if cfg!(windows) {
            self.text.clear();
            for part in parts {
                self.text.extend(part.chars().map(|c| if c == '/' { '\\' } else { c }));
            }
            self.sink.arg(Arg::Text(&self.text));
        } else {
            self.arg(parts);
        }
    }

    /// An option and its value: `name`, then the join of `value`.
    fn option(&mut self, name: &str, value: &[&str]) {
        self.sink.arg(Arg::Text(name));
        self.arg(value);
    }

    /// An argument: the join of `before`, the value of `at`, then the join of `after`.
    fn arg_at(&mut self, before: &[&str], at: Symbol, after: &[&str]) {
        let before = join(&mut self.text, before);
        let after = join(&mut self.after, after);
        self.sink.arg(Arg::At { before, at, after });
    }

    /// A discovered argument for an action that reads run `run`: `prefix`, then `part`.
    fn part(&mut self, prefix: &str, part: &Part, run: u32) {
        match part.arg(run) {
            Arg::Text(text) => self.arg(&[prefix, text]),
            Arg::At { before, at, after } => self.arg_at(&[prefix, before], at, &[after]),
        }
    }

    fn arg_fmt(&mut self, text: fmt::Arguments<'_>) {
        self.text.clear();
        self.text.write_fmt(text).unwrap_or_default();
        self.sink.arg(Arg::Text(&self.text));
    }

    /// The variable `name`: the join of `value`.
    fn var(&mut self, name: &str, value: &[&str]) {
        let value = join(&mut self.text, value);
        self.sink.var(name, Arg::Text(value));
    }

    /// The variable `name`: the value of `at`, then the join of `after`.
    fn var_at(&mut self, name: &str, at: Symbol, after: &[&str]) {
        let after = join(&mut self.after, after);
        self.sink.var(name, Arg::At { before: "", at, after });
    }

    fn var_fmt(&mut self, name: &str, value: fmt::Arguments<'_>) {
        self.text.clear();
        self.text.write_fmt(value).unwrap_or_default();
        self.sink.var(name, Arg::Text(&self.text));
    }
}

/// Resolves a relative linker path at the workspace root for the compiler and build scripts.
fn linker_value<'a>(buffer: &'a mut String, before: &'static str, program: &'a str) -> Arg<'a> {
    if Path::new(program).is_relative() && program.contains(std::path::is_separator) {
        Arg::At {
            before,
            at: Symbol::Root,
            after: join(buffer, &["/", program]),
        }
    } else {
        Arg::Text(join(buffer, &[before, program]))
    }
}

/// The join of `parts`: the part itself when there is one, or else their join in `buffer`.
fn join<'a>(buffer: &'a mut String, parts: &[&'a str]) -> &'a str {
    if let [part] = parts {
        return part;
    }
    buffer.clear();
    for part in parts {
        buffer.push_str(part);
    }
    buffer
}

/// The value of rustc and Cargo for the debug level `level` of a profile.
pub(crate) fn debuginfo(level: &str) -> &'static str {
    match level {
        "none" => "0",
        "line-directives" => "line-directives-only",
        "line-tables" => "line-tables-only",
        "limited" => "1",
        _ => "2",
    }
}

/// Writes the codegen flags of a unit for its profile and consumers. `holds` tells whether the unit holds its debug data
/// itself ([`Lowering::holds_debug`]). `debugged` says that it keeps the debug information of the units that it links
/// ([`Lowering::debugged`]). `shared` says that a host library links its object code ([`Lowering::shared`]).
fn codegen_flags(
    out: &mut Parts<'_, impl Sink>,
    (codegen, holds): (&Codegen, bool),
    (unit, debugged, shared): (&Unit, bool, bool),
    facts: &Facts,
) {
    let on = |on: bool| if on { "on" } else { "off" };
    out.option("-C", &["opt-level=", codegen.opt_level]);
    out.option("-C", &["debuginfo=", debuginfo(codegen.debug)]);
    if codegen.codegen_units != 0 {
        out.arg(&["-C"]);
        out.arg_fmt(format_args!("codegen-units={}", codegen.codegen_units));
    }
    if let Some(panic) = codegen.panic {
        out.option("-C", &["panic=", panic]);
    }
    out.option("-C", &["debug-assertions=", on(codegen.debug_assertions)]);
    out.option("-C", &["overflow-checks=", on(codegen.overflow_checks)]);
    if codegen.frame_pointers {
        out.option("-C", &["force-frame-pointers=yes"]);
    }
    match (unit.lto, shared) {
        (Lto::Object, _) => {
            out.option("-C", &["embed-bitcode=no"]);
            if codegen.lto == "disabled" {
                out.option("-C", &["lto=off"]);
            }
        }
        (Lto::Bitcode, false) => out.option("-C", &["linker-plugin-lto"]),
        (Lto::Bitcode, true) | (Lto::Both, _) => {}
        (Lto::Link, _) => out.option("-C", &["lto=", codegen.lto]),
    }
    let apple = facts.has("target_vendor", Some("apple"));
    // rustc strips an Apple binary with a process of its own. A host unit is never shipped.
    if codegen.strip {
        out.option("-C", &["strip=symbols"]);
    } else if codegen.debug == "none" && !debugged && !(unit.role == Role::Host && apple) {
        out.option("-C", &["strip=debuginfo"]);
    }
    let split = apple || facts.has("target_os", Some("linux"));
    if codegen.debug != "none"
        && let Some(layout) = codegen.split_debuginfo
    {
        out.option("-C", &["split-debuginfo=", layout]);
    } else if codegen.debug != "none" && split {
        // A developer build (disk spec D6): a Mac link keeps its objects for the debug map, which names each object of
        // a library in its archive, so a Mac compile that does not link keeps no object beside its archive. A Linux
        // compile keeps its debug data in `.dwo` files, so no link copies it. A unit that holds its debug data names no
        // file of the store (owner, 2026-12-02): ELF keeps it in the binary, and a Mac link packs it in a dSYM beside
        // the binary. rustc runs `dsymutil` before it strips the debug map, so the dSYM keeps the debug data of each
        // object. ld64 derives `LC_UUID` and the code signature from that debug map, so on macOS those two differ by
        // store.
        let layout = match (holds, apple, linked(unit)) {
            (true, true, true) => "packed",
            (true, ..) | (false, true, false) => "off",
            (false, ..) => "unpacked",
        };
        if facts.split_debuginfo(Some(layout)).is_none() {
            return;
        }
        out.option("-C", &["split-debuginfo=", layout]);
        if layout == "packed" && !codegen.strip {
            out.option("-C", &["strip=debuginfo"]);
        }
    }
}

/// Whether rustc links `u`: each crate but a library, and each test harness.
pub(crate) fn linked(u: &Unit) -> bool {
    u.harness || u.crate_types.of(u.kind).any(|kind| !matches!(kind, "lib" | "rlib"))
}

/// Whether a crate of `kind` is the library of its package, as Cargo counts it: `-l` goes to it alone.
const fn library(kind: CrateKind) -> bool {
    matches!(
        kind,
        CrateKind::Lib | CrateKind::ProcMacro | CrateKind::Cdylib | CrateKind::Staticlib
    )
}

/// Whether the link arguments of `scope` apply to the compile of `u` (Cargo's `LinkArgTarget::applies_to`).
fn applies(scope: &Scope, u: &Unit, names: &Interner) -> bool {
    match scope {
        Scope::All => true,
        Scope::Cdylib => u.crate_types.has(u.kind, "cdylib") && !u.harness,
        Scope::Bins => u.kind == CrateKind::Bin,
        Scope::Bin(name) => u.kind == CrateKind::Bin && names.text(u.krate) == name,
        Scope::Tests => u.kind == CrateKind::Test,
        Scope::Benches => u.kind == CrateKind::Bench,
        Scope::Examples => u.kind == CrateKind::Example,
    }
}

/// Whether the search path `part` of a run, after a kind such as `native=`, is `place` or lies below it. `place` is a
/// path below the output directory of that run, and starts with `/`. The comparison takes whole names, as
/// `Path::starts_with` in Cargo.
fn below(part: &Part, place: &str) -> bool {
    let Some((at, Symbol::Out)) = part.at else {
        return false;
    };
    let Some((kind, path)) = part.text.split_at_checked(at as usize) else {
        return false;
    };
    matches!(kind, "" | "native=" | "crate=" | "dependency=" | "framework=" | "all=")
        && Path::new(path).starts_with(place)
}

/// `CARGO_BIN_EXE_<name>` for each binary that `unit` runs: its final file in `target/`.
fn exes(units: &Units, names: &Interner, unit: usize, out: &mut Parts<'_, impl Sink>) {
    let mut name = String::new();
    for input in &units.units[unit].inputs {
        if let Input::Exe(bin) = *input {
            name.clear();
            name.push_str("CARGO_BIN_EXE_");
            name.push_str(names.text(units.units[bin.index()].krate));
            out.var_at(&name, Symbol::Exe(bin), &[]);
        }
    }
}

/// Whether `u`'s files take `-<hex>`. Libraries and proc macros need it
/// because compiles select them by name among others. A primary Rust dynamic library keeps its public name in each consumer.
/// A test binary and a fuzz binary need it because each runs beside
/// the others in `deps/`, and its PDB has the name that the binary holds. Other outputs are their crate's sole file in
/// that directory. They retain names referenced by other files, such as PDBs or import-library DLLs.
fn suffixed(u: &Unit, primary: bool) -> bool {
    u.harness
        || matches!(
            u.kind,
            CrateKind::ProcMacro | CrateKind::Test | CrateKind::Bench | CrateKind::Fuzz
        )
        || u.kind == CrateKind::Lib && !(primary && u.crate_types.has(u.kind, "dylib"))
}

/// The name of a unit's output, with the prefix and extension of its crate type.
fn file_name(
    names: &Interner,
    unit: &Unit,
    (prefix, extension): (&str, &str),
    primary: bool,
    write: impl FnOnce(&[&str]),
) {
    let id = unit.id.hex();
    let krate = crate_name(names.text(unit.krate));
    match suffixed(unit, primary) {
        true => write(&["/", prefix, &krate, "-", id.digits(METADATA), extension]),
        false => write(&["/", prefix, &krate, extension]),
    }
}

/// The crate name of rustc: `_` for each `-`.
pub(crate) fn crate_name(name: &str) -> Cow<'_, str> {
    if name.contains('-') {
        Cow::Owned(name.replace('-', "_"))
    } else {
        Cow::Borrowed(name)
    }
}

/// `name` in the name of a variable, as Cargo writes it: in upper case, with `_` for `-`.
fn upper(name: &str) -> impl Iterator<Item = char> + '_ {
    (name.chars().flat_map(char::to_uppercase)).map(|c| if c == '-' { '_' } else { c })
}

/// Writes the variable name `prefix` and `name` (see [`upper`]) into `buffer`.
fn variable(buffer: &mut String, prefix: &str, name: &str) {
    buffer.clear();
    buffer.push_str(prefix);
    buffer.extend(upper(name));
}

/// `CARGO_<KIND>_<what>_<DEP>`: the variable of the `FILE` or the `DIR` of an artifact of `kind` of the dependency alias
/// `dep`.
pub(crate) fn short_variable(kind: CrateKind, what: &str, dep: &str) -> String {
    let [kind, dep] = [kind.as_str(), dep].map(|name| upper(name).collect::<String>());
    format!("CARGO_{kind}_{what}_{dep}")
}

/// `CARGO_<KIND>_FILE_<DEP>_<name>`: the variable of each artifact file, with its [`target_name`].
pub(crate) fn artifact_variable(kind: CrateKind, dep: &str, krate: &str) -> String {
    format!("{}_{}", short_variable(kind, "FILE", dep), target_name(kind, krate))
}

/// The variables of the artifact files that `unit` takes: the name, whether the value is the directory of the file, and
/// the unit that builds the file. A plan gives no name to two units.
///
/// They are the variables of Cargo (`get_env` in `compiler/artifact.rs` of Cargo 39eba940b): [`artifact_variable`],
/// `CARGO_<KIND>_FILE_<DEP>` for a target with the name of its alias, and `CARGO_<KIND>_DIR_<DEP>`. Cargo gives each
/// artifact its own directory and sets the directory variable again for each one, so it names the last directory.
pub(crate) fn artifact_variables(units: &Units, names: &Interner, unit: &Unit) -> BTreeSet<(String, bool, Id<Unit>)> {
    let (mut variables, mut known) = (BTreeSet::new(), FastSet::default());
    // The inputs come in the order of their aliases, then of the names of their artifacts. So in reverse, the last
    // artifact of an alias and a kind comes first.
    for input in unit.inputs.iter().rev() {
        let Input::File { name, unit: producer } = *input else {
            continue;
        };
        let artifact = &units.units[producer.index()];
        let (kind, dep, krate) = (artifact.kind, names.text(name), names.text(artifact.krate));
        variables.insert((artifact_variable(kind, dep, krate), false, producer));
        if target_name(kind, krate) == dep {
            variables.insert((short_variable(kind, "FILE", dep), false, producer));
        }
        if known.insert((name, kind)) {
            variables.insert((short_variable(kind, "DIR", dep), true, producer));
        }
    }
    variables
}

/// `/` before a package directory, or nothing for the root package.
pub(crate) fn slash(dir: &str) -> &'static str {
    if dir.is_empty() { "" } else { "/" }
}

/// The Cargo source of the package of `u`: the registry or the git source of a tree in the store. A path package has
/// none.
pub(crate) fn source<'n>(names: &'n Interner, u: &Unit) -> Option<Cow<'n, str>> {
    match u.place {
        Place::Store { identity, .. } => Some(crate::view::cargo::source(names.text(identity))),
        Place::Git { cargo, .. } => Some(Cow::Borrowed(names.text(cargo))),
        Place::Member | Place::Path => None,
    }
}

/// What the directory of the package of `u` is relative to: the root of the store for a tree, else the project root.
pub(crate) const fn base(u: &Unit) -> Symbol {
    match u.place {
        Place::Store { .. } | Place::Git { .. } => Symbol::Store,
        Place::Member | Place::Path => Symbol::Root,
    }
}

/// The directory of the package of `u`: the symbol that it is relative to ([`base`]), and the text after the symbol.
///
/// `copy` names the output directory of the run of the build script of a package of the store. The run itself goes on
/// the private copy of the package there, and each compile of the package reads the copy when the run changed it. The
/// copy of `src-v1/<tree>/<dir>` is `/source/<tree>/<dir>` below that directory, so each level of the tree above the
/// package has a directory there.
pub(crate) fn package_dir<'n>(names: &'n Interner, u: &Unit, copy: Option<Symbol>) -> (Symbol, [&'n str; 2]) {
    let dir = names.text(u.dir);
    match (base(u), copy) {
        (Symbol::Store, Some(out)) => {
            let tree = crate::store::git_tree_of(dir).unwrap_or(dir);
            let name = tree.rfind('/').map_or(0, |at| at + 1);
            (out, ["/source/", dir.get(name..).unwrap_or(dir)])
        }
        (Symbol::Root, _) if Path::new(dir).has_root() || Path::new(dir).starts_with("..") => {
            (Symbol::ExternalRoot, ["/", dir])
        }
        (base, _) => (base, [slash(dir), dir]),
    }
}

/// The directory of the tree whose private copy is at `place`, both relative to the store: the inverse of
/// [`package_dir`] for a copy, which is `/source/<tree>/<dir>` below an output directory. `None` for another place.
pub(crate) fn copied(place: &str) -> Option<String> {
    let (_, tree) = place.strip_prefix("out/")?.split_once("/source/")?;
    Some(format!("src-v1/{tree}"))
}

impl Persist for Mode {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        e.tag(*self as u8);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Check),
            1 => Some(Self::Build),
            _ => None,
        }
    }
}

persist!(Abi {
    version,
    description,
    homepage,
    license,
    license_file,
    repository,
    readme,
    rust_version,
    checks,
    lints,
    apart,
    clippy,
    links,
    primary,
    crates,
    undocumented,
    cfgs
});

impl Persist for Lowering {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.abi.encode(e);
        self.package.encode(e);
        // The pair of raw IDs of each run, as a `Vec<(u32, u32)>` encodes them.
        e.allocation(self.runs.len().saturating_mul(size_of::<(u32, u32)>()));
        e.seq(&self.runs, |e, (build, unit)| (build.raw(), unit.raw()).encode(e));
        self.run_of.encode(e);
        self.twins.encode(e);
        self.shared.encode(e);
        self.lints.encode(e);
        self.compilers.encode(e);
        self.unused_externs.encode(e);
        self.msvc_entry.encode(e);
        self.once.encode(e);
        self.generated.encode(e);
        self.tests.encode(e);
        self.sanitizer.encode(e);
        self.mode.encode(e);
        self.expands.encode(e);
        self.debugged.encode(e);
        self.builds.encode(e);
        self.clippy.encode(e);
        self.deployment.encode(e);
        self.steps.encode(e);
        let left: Vec<(u32, u32)> = self.left.iter().map(|(gone, kept)| (gone.raw(), kept.raw())).collect();
        left.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let abi = Persist::decode(d)?;
        let package = Persist::decode(d)?;
        let runs = d.seq(|d| {
            let (build, unit) = <(u32, u32)>::decode(d)?;
            Some((Id::from_raw(build), Id::from_raw(unit)))
        })?;
        Some(Self {
            abi,
            package,
            runs,
            run_of: Persist::decode(d)?,
            twins: Persist::decode(d)?,
            shared: Persist::decode(d)?,
            lints: Persist::decode(d)?,
            compilers: Persist::decode(d)?,
            unused_externs: Persist::decode(d)?,
            msvc_entry: Persist::decode(d)?,
            once: Persist::decode(d)?,
            generated: Persist::decode(d)?,
            tests: Persist::decode(d)?,
            sanitizer: Persist::decode(d)?,
            mode: Persist::decode(d)?,
            expands: Persist::decode(d)?,
            debugged: Persist::decode(d)?,
            builds: Persist::decode(d)?,
            clippy: Persist::decode(d)?,
            deployment: Persist::decode(d)?,
            steps: Persist::decode(d)?,
            left: (<Vec<(u32, u32)>>::decode(d)?.into_iter())
                .map(|(gone, kept)| (Id::from_raw(gone), Id::from_raw(kept)))
                .collect(),
        })
    }
}

impl Persist for Step {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.unit.raw().encode(e);
        self.shared.encode(e);
        self.requested.encode(e);
        self.private.encode(e);
        self.after.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            unit: Id::from_raw(Persist::decode(d)?),
            shared: Persist::decode(d)?,
            requested: Persist::decode(d)?,
            private: Persist::decode(d)?,
            after: Persist::decode(d)?,
        })
    }
}

persist!(Compiler {
    name,
    selection,
    identity,
    facts,
    files,
    check_cfg,
    pipelined,
    embed_metadata,
    lld,
    lld_link,
    remap_cwd,
    builtin_llvm,
    backends,
    nightly,
    release,
    clippy,
    collector
});

persist!(Clippy { config, members });

impl Persist for Part {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.text.encode(e);
        e.option(self.at.as_ref(), |e, &(at, symbol)| {
            e.u32(at);
            e.tag(match symbol {
                Symbol::Root => 1,
                Symbol::Store => 2,
                _ => 0,
            });
        });
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let text = Persist::decode(d)?;
        let at = d.option(|d| {
            let at = d.u32()?;
            let symbol = match d.u8()? {
                0 => Symbol::Out,
                1 => Symbol::Root,
                2 => Symbol::Store,
                _ => return None,
            };
            Some((at, symbol))
        })?;
        Some(Self { text, at })
    }
}

impl Persist for Scope {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        let (tag, name) = match self {
            Self::All => (0, None),
            Self::Cdylib => (1, None),
            Self::Bins => (2, None),
            Self::Bin(name) => (3, Some(name)),
            Self::Tests => (4, None),
            Self::Benches => (5, None),
            Self::Examples => (6, None),
        };
        e.tag(tag);
        if let Some(name) = name {
            name.encode(e);
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(match d.u8()? {
            0 => Self::All,
            1 => Self::Cdylib,
            2 => Self::Bins,
            3 => Self::Bin(Persist::decode(d)?),
            4 => Self::Tests,
            5 => Self::Benches,
            6 => Self::Examples,
            _ => return None,
        })
    }
}

persist!(Found {
    cfgs,
    checks,
    env,
    libs,
    search,
    args,
    metadata,
    private
});
