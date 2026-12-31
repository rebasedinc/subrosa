//! Plan actions. Each unit's compile appears at the unit's index. Build script runs follow.
//! The plan keeps what lowering reads, and each reader lowers the actions that it needs. The graph gives what each
//! action needs of others, the key of each final action, and its execution contract.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    profile,
    units::{Input, Place, Plan, Request, Role, Unit, Units},
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder, Hashing},
    engine::{Cx, Failure, Query, Reads, inputs::Digest},
    format::{native, toml},
    model::{
        Id, Interner, Sym,
        hash::{FastMap, FastSet},
    },
    project::{self, CrateKind, Dependency, EnvValue, Load, Resolve, Root},
    source::Acquired,
    sys::{fs::slashed, process::same_variable},
    toolchain::{
        self, Facts, Selection,
        lower::{
            Abi, Arg, Clippy, DEPLOYMENT, Found, Listing, Lowering, Mode, Sink, Symbol, artifact_variables, linked,
            slash,
        },
    },
};

/// The actions of a request in one mode.
#[derive(Debug)]
pub(crate) struct Lowered;

impl Query for Lowered {
    const NAME: &'static str = "Lowered";
    type Key = (Root, Request, Mode);
    type Value = Lowering;

    async fn compute(cx: &mut Cx<'_>, (root, request, mode): &(Root, Request, Mode)) -> Result<Lowering, Failure> {
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let outline = cx.get::<Load>(root).await?;
        // The compiler of the request comes first.
        let mut used: Vec<usize> = units.units.iter().map(|unit| unit.compiler).chain([0]).collect();
        used.sort_unstable();
        used.dedup();
        let (mut compilers, mut toolchains) = (Vec::with_capacity(used.len()), Vec::with_capacity(used.len()));
        let mut records = Vec::with_capacity(used.len());
        for name in used {
            let selection = request.compiler(cx, root, name).await?;
            // Another compiler takes the facts of a target with its first unit for it ([`Lowering::artifacts`]).
            let target = match name {
                0 => (outline.shared(request.triple()?), request.sanitizer),
                _ => (None, None),
            };
            let platform = toolchain::platform(cx, selection.clone(), target).await?;
            let toolchain = &platform.toolchain;
            let has = |capability: &str| (toolchain.capabilities.each()).any(|(name, has)| name == capability && has);
            let profile = outline.named(name).1.unwrap_or(&request.profile);
            records.push(has("unused-externs-silent"));
            compilers.push(toolchain::lower::Compiler {
                name,
                selection,
                identity: toolchain.identity.digest(),
                facts: [platform.host, platform.target]
                    .into_iter()
                    .map(|facts| Ok((cx.intern(&facts.target)?, (*facts).clone())))
                    .collect::<Result<_, Failure>>()?,
                files: Vec::new(),
                check_cfg: has("check-cfg"),
                pipelined: has("json-artifacts"),
                embed_metadata: has("embed-metadata"),
                lld: has("lld"),
                lld_link: has("lld-link"),
                remap_cwd: has("remap-cwd-prefix"),
                builtin_llvm: toolchain.identity.field("LLVM version").is_some(),
                backends: toolchain::selected_backends(cx, toolchain, &units, &root.dir).await?,
                nightly: toolchain.nightly(),
                release: profile::chain(&outline.settings.profiles, profile)
                    .is_some_and(|(base, ..)| matches!(base, "release" | "bench" | "dist" | "profiling" | "fuzz")),
                clippy: None,
                // The editor and agent queries read the facts.
                collector: match *mode == Mode::Check && request.docs.is_none() {
                    true => toolchain.collector(cx).await?.map(|(key, _)| key),
                    false => None,
                },
            });
            toolchains.push(platform.toolchain);
        }
        let named: Vec<usize> = compilers.iter().map(|compiler| compiler.name).collect();
        let of = |unit: &Unit| named.iter().position(|name| *name == unit.compiler).unwrap_or_default();
        let mut members = FastMap::default();
        for dir in outline.packages.iter() {
            members.insert(slashed(dir), dir.to_path_buf());
        }
        let primary: FastSet<Sym> = {
            let names = cx.names().read();
            (units.roots.iter())
                .map(|root| &units.units[root.index()])
                .filter(|root| root.role != Role::Lint)
                .map(|root| root.package)
                .filter(|pkg| request.docs.as_ref().is_none_or(|docs| docs.names(names.text(*pkg))))
                .collect()
        };
        let mut abi = Vec::new();
        let mut known = FastMap::default();
        let mut package = Vec::with_capacity(units.units.len());
        let mut expands = Vec::with_capacity(units.units.len());
        let mut debugged = Vec::with_capacity(units.units.len());
        let mut unused_externs = Vec::with_capacity(units.units.len());
        for unit in &units.units {
            cx.cooperate().await;
            // Units follow their inputs. A library can re-export a proc macro from any of its Rust dependencies.
            expands.push(unit.inputs.iter().any(|input| match *input {
                Input::Link { unit: library, .. } => {
                    units.units[library.index()].kind == CrateKind::ProcMacro || expands[library.index()]
                }
                Input::File { .. } | Input::Run(_) | Input::Exe(_) => false,
            }));
            // As in Cargo (`deps_have_debuginfo`), a unit keeps the debug information of each unit that it reaches
            // through its inputs. A proc macro and the run of a build script link apart, so it reaches nothing through
            // them.
            debugged.push(unit.inputs.iter().any(|input| match *input {
                Input::Link { unit: input, .. } | Input::File { unit: input, .. } | Input::Exe(input) => {
                    let reached = &units.units[input.index()];
                    reached.kind != CrateKind::ProcMacro
                        && (units.codegen[reached.codegen.index()].debug != "none" || debugged[input.index()])
                }
                Input::Run(_) => false,
            }));
            // A member compile keeps a record of its unused direct aliases on a toolchain with the native mode.
            // A member whose crate prelude names the owned lint leaves that lint to rustc, as under stable Cargo,
            // so it keeps none.
            let member_root = records[of(unit)]
                .then(|| unit.member_root(&root.dir, &cx.names().read()))
                .flatten();
            unused_externs.push(match member_root {
                Some(path) => *cx.get::<project::CanRecordUnused>(&path).await?,
                None => false,
            });
            // A vendor ships no Clippy. A package can have crates of its compiler and of that of the project.
            let released = compilers[of(unit)].selection.custom.is_none();
            let index = match known.get(&(unit.dir, unit.place, released)) {
                Some(&index) => index,
                None => {
                    let dir = cx.names().read().text(unit.dir).to_owned();
                    let value = match (unit.place, members.get(&dir)) {
                        (Place::Member, Some(path)) => cx.get::<Resolve>(&(root.clone(), path.clone())).await?,
                        (Place::Store { .. } | Place::Git { .. }, _) => cx.get::<Acquired>(&dir).await?,
                        _ => cx.get::<Dependency>(&(root.dir.clone(), PathBuf::from(dir))).await?,
                    };
                    let mut facts = Abi::of(
                        cx,
                        &value,
                        (unit.member(), unit.member() && primary.contains(&unit.package)),
                        outline.settings.clippy,
                    )?;
                    facts.clippy &= released;
                    abi.push(facts);
                    let index = u32::try_from(abi.len() - 1).unwrap_or(u32::MAX);
                    known.insert((unit.dir, unit.place, released), index);
                    index
                }
            };
            package.push(index);
        }
        // Documentation needs metadata for the API rustdoc sees. Clippy sets its own cfg and can change that API.
        let mut config = None;
        if *mode == Mode::Check && request.docs.is_none() && abi.iter().any(|abi| abi.clippy) {
            for (compiler, toolchain) in compilers.iter_mut().zip(&toolchains) {
                let linted = |(unit, &at): (&Unit, &u32)| unit.compiler == compiler.name && abi[at as usize].clippy;
                if units.units.iter().zip(&package).any(linted) {
                    compiler.clippy = Some(clippy_driver(cx, (&compiler.selection, toolchain)).await?);
                }
            }
            config = Some(clippy(cx, root, &outline.packages).await?);
        }
        // An explicit unpacked layout on older Linux compilers needs a separate output directory for each build.
        let old_unpacked = {
            let names = cx.names().read();
            units.units.iter().any(|unit| {
                let (code, at) = (&units.codegen[unit.codegen.index()], of(unit));
                let toolchain = &toolchains[at];
                unit.member()
                    && unit.role == Role::Target
                    && code.debug != "none"
                    && project::split_debug(code.flags(&names)).0.or(code.split_debuginfo) == Some("unpacked")
                    && compilers[0].facts[1].1.has("target_os", Some("linux"))
                    && !toolchain::unique_dwo(&toolchain.release, toolchain.identity.field("commit-date"))
            })
        };
        let mut lowering = Lowering {
            abi,
            package,
            runs: Vec::new(),
            run_of: Vec::new(),
            twins: Vec::new(),
            shared: Vec::new(),
            lints: outline.settings.lints.clone(),
            compilers,
            unused_externs,
            msvc_entry: cfg!(windows) && *cx.get::<crate::exec::LinkerEntry>(&0).await?,
            once: request.once || old_unpacked,
            generated: Vec::new(),
            tests: request.tests,
            sanitizer: request.sanitizer,
            mode: *mode,
            expands,
            debugged,
            builds: Vec::new(),
            clippy: config,
            deployment: (outline.settings.env.iter())
                .filter(|(name, _)| DEPLOYMENT.iter().any(|(_, variable)| variable == name))
                .filter_map(|(name, value)| match value {
                    EnvValue::Text(text) => Some((name, text)),
                    EnvValue::Path(_) | EnvValue::Revision => None,
                })
                .map(|(name, text)| Ok((cx.intern(name)?, cx.intern(text)?)))
                .collect::<Result<_, Failure>>()?,
            steps: Vec::new(),
            left: Vec::new(),
        };
        if outline.domains.len() > 1 {
            lowering.native_owners(&units, &cx.names().read())?;
        }
        // trybuild checks the cases of a set with no pass case, and builds those of a set with one, so an error after
        // monomorphization fails them.
        let passes: Vec<(Sym, Option<Sym>)> = (units.units.iter())
            .filter(|unit| unit.kind == CrateKind::Test && unit.set.is_some())
            .map(|unit| (unit.package, unit.set))
            .collect();
        let checks: Vec<bool> = (units.units.iter())
            .map(|unit| unit.kind == CrateKind::Ui && !passes.contains(&(unit.package, unit.set)))
            .collect();
        lowering.artifacts(cx, &units, &checks).await?;
        // The sources of a library need none. Each other project takes the library that its toolchain lacks from them.
        if toolchain::sysroot_of(&root.dir).is_none() {
            for (at, toolchain) in toolchains.iter().enumerate() {
                for index in 0..lowering.compilers[at].facts.len() {
                    let compiler = &lowering.compilers[at];
                    let facts = &compiler.facts[index].1;
                    let read = |unit| {
                        lowering
                            .target_facts(unit)
                            .is_some_and(|read| std::ptr::eq(read, facts))
                    };
                    if facts.library.is_none() && units.units.iter().any(read) {
                        let entries = &outline.settings.targets;
                        let library = crate::exec::library(cx, (compiler, toolchain), (facts, entries)).await?;
                        lowering.compilers[at].facts[index].1.library = Some(library);
                    }
                }
            }
        }
        lowering.twins(&units);
        lowering.runs(&units)?;
        if (request.docs.is_none() && units.doctests.is_empty())
            || (toolchains.iter())
                .all(|toolchain| toolchain::rustdoc_remap(&toolchain.release, toolchain.identity.field("commit-date")))
        {
            lowering.generated_sources(cx, &units).await?;
        }
        if let Some(docs) = &request.docs {
            (lowering.steps, lowering.left) = super::docs::steps(&units, &lowering, &cx.names().read(), docs);
        }
        Ok(lowering)
    }
}

/// The identity of the driver of each Clippy compile with `toolchain`, which `selection` selects.
///
/// # Errors
///
/// SR2005 for a toolchain with no `clippy-driver`.
async fn clippy_driver(
    cx: &mut Cx<'_>,
    (selection, toolchain): (&Selection, &toolchain::Toolchain),
) -> Result<B3, Failure> {
    let path = Path::new("bin").join(format!("clippy-driver{}", std::env::consts::EXE_SUFFIX));
    Ok(
        match toolchain::tool(cx, (selection, toolchain), ("clippy", &toolchain.host, &path)).await? {
            toolchain::Tool::Local(path) => (*cx.get::<Digest>(&path).await?).unwrap_or_else(|| B3::of(b"")),
            toolchain::Tool::Installed(component) => B3::of(component.archives.gzip.hash.as_bytes()),
        },
    )
}

/// The configuration of Clippy at the root of the project at `root`, and the nearest one below the root of each member
/// of `packages`.
///
/// # Errors
///
/// SR1021 for an `msrv` in the configuration of the root.
async fn clippy(cx: &mut Cx<'_>, root: &Root, packages: &crate::sys::fs::Paths) -> Result<Clippy, Failure> {
    let real = project::real(cx, root).await?;
    let mut members = Vec::new();
    for dir in packages.iter() {
        if let Some(config) = project::CLIPPY.nearest(cx, &real, dir).await? {
            members.push((slashed(dir), config));
        }
    }
    Ok(Clippy {
        config: clippy_config(cx, &real).await?.is_some(),
        members,
    })
}

/// Find the root configuration without selecting a driver. Only a workspace-wide `msrv` replaces every package minimum.
pub(crate) async fn clippy_config(cx: &mut impl Reads, root: &Path) -> Result<Option<PathBuf>, Failure> {
    let Some(path) = project::CLIPPY.at_root(cx, root).await? else {
        return Ok(None);
    };
    let bytes = cx.read(&path).await?;
    let bytes = bytes.as_deref().map_or(&[][..], |bytes| &bytes[..]);
    if let Ok(document) = toml::parse(bytes)
        && let Some((key, _)) = document.entries(document.root()).find(|(key, _)| &*key.name == "msrv")
    {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let error = Diagnostic::error("SR1021", format!("`{name}` sets `msrv`"))
            .with_source(name.as_ref(), String::from_utf8_lossy(bytes))
            .label(key.span.range(), "Clippy takes it for each package")
            .note("Clippy reads the `rust-version` of each package")
            .help("remove `msrv`, and set `rust-version` in the manifest of each package");
        return Err(vec![error]);
    }
    Ok(Some(path))
}

/// What an action needs of another action before it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Artifact {
    /// The metadata of a library.
    Metadata,
    /// A complete library.
    Library,
    /// A complete build script.
    Executable,
    /// The end of a run: its outputs and the cfgs, flags, and variables that it discovers.
    Run,
    /// A complete artifact file.
    File,
}

/// One edge of the action graph: the action that is needed, and what of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Need {
    /// The action, by its index in the plan.
    pub action: u32,
    /// What the action needs of it.
    pub artifact: Artifact,
}

/// The ordered inputs of all actions in one execution. Scheduling adds only its own dependencies.
pub(crate) struct Dependencies {
    offsets: Vec<usize>,
    edges: Vec<Need>,
    consumed: Vec<bool>,
}

impl Dependencies {
    pub(crate) fn new(lowering: &Lowering, units: &Units) -> Self {
        let mut offsets = Vec::with_capacity(lowering.len() + 1);
        let mut edges = Vec::with_capacity(lowering.len());
        offsets.push(0);
        for index in 0..lowering.len() {
            lowering.append_needs(units, index, &mut edges);
            offsets.push(edges.len());
        }
        let mut consumed = vec![false; lowering.len()];
        for edge in &edges {
            consumed[edge.action as usize] = true;
        }
        Self {
            offsets,
            edges,
            consumed,
        }
    }

    /// Whether another action can read the output of this action.
    pub(crate) fn consumed(&self, index: usize) -> bool {
        self.consumed[index]
    }

    pub(crate) fn get(&self, index: usize) -> &[Need] {
        &self.edges[self.offsets[index]..self.offsets[index + 1]]
    }

    pub(crate) fn order(&self) -> Result<Vec<usize>, Vec<usize>> {
        super::dependency_order(self.offsets.len() - 1, |at| self.get(at), |need| need.action as usize)
    }

    /// Whether each action is one of `starts` or one that such an action needs, also through another action.
    #[must_use]
    pub(crate) fn wanted(&self, starts: impl IntoIterator<Item = usize>) -> Vec<bool> {
        let mut wanted = vec![false; self.offsets.len() - 1];
        let mut stack: Vec<usize> = starts.into_iter().collect();
        while let Some(index) = stack.pop() {
            if !std::mem::replace(&mut wanted[index], true) {
                stack.extend(self.get(index).iter().map(|need| need.action as usize));
            }
        }
        wanted
    }
}

/// The fields of the execution contract of an action. An action writes only `Out`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contract {
    /// What it reads beyond its needs: the directory of its package, as the path after `Root`.
    pub reads: String,
    /// Whether its code can start processes: a linker, a build script, or a proc macro.
    pub processes: bool,
    /// Why the result never enters a shared tier.
    pub uncached: Option<&'static str>,
}

const UNLISTED: &str = "the linker writes no list of the files that it reads";
const INCREMENTAL: &str = "an incremental compile reads the private state of its slot";

/// The digest of an output that a consumer reads, from the action and the text after its symbol.
pub(crate) type Outputs<'a> = &'a dyn Fn(u32, &str) -> B3;

/// What a run discovered, by its action.
pub(crate) type Founds<'a> = &'a dyn Fn(u32) -> Option<Arc<Found>>;

/// The closure digest of a library, by its action, for a consumer that reads its metadata or not.
pub(crate) type Closures<'a> = &'a dyn Fn(u32, bool) -> B3;

/// The tags for arguments, variables, loaded libraries, and the end of an invocation key.
const ARGUMENT: u8 = 0;
const VARIABLE: u8 = 1;
const END: u8 = 2;
const LOADED: u8 = 3;
const CANDIDATE: u8 = 4;
const EXTERNAL_PACKAGE: u8 = 6;
const BACKEND: u8 = 7;
const BACKEND_HOST: u8 = 8;
const SCRIPT_VARIABLE: u8 = 9;
const GENERATED_DIRECTORY: u8 = 10;
const LIBRARY: u8 = 11;
const GENERATOR: u8 = 12;

impl Lowering {
    /// Each domain resolves separately. Only a final link can bring two owners together.
    /// A build script and a proc macro link their own inputs, apart from their callers.
    fn native_owners(&self, units: &Units, names: &Interner) -> Result<(), Failure> {
        let mut claimed = FastSet::default();
        if !self
            .abi
            .iter()
            .filter_map(|abi| abi.links)
            .any(|name| !claimed.insert(name))
        {
            return Ok(());
        }
        let links = Id::range(units.units.len())
            .zip(&units.units)
            .filter(|(_, unit)| linked(unit))
            .map(|(id, unit)| (id, &unit.inputs));
        let mut owners = FastMap::default();
        for (root, inputs) in links.chain(units.doctests.iter().map(|(lib, inputs)| (*lib, inputs))) {
            owners.clear();
            let unit = &units.units[root.index()];
            let libraries = units.closure(inputs);
            let own = (unit.kind != CrateKind::Build).then_some(root);
            let linked = libraries
                .iter()
                .filter(|id| units.units[id.index()].kind != CrateKind::ProcMacro);
            for id in own.into_iter().chain(linked) {
                let package = self.package[id.index()];
                if let Some(name) = self.abi[package as usize].links
                    && let Some(other) = owners.insert(name, id)
                    && self.package[other.index()] != package
                {
                    let owner = |id: Id<Unit>| {
                        let u = &units.units[id.index()];
                        let name = names.text(u.package);
                        if u.member() {
                            format!("`{name}`")
                        } else {
                            format!("`{name}` ({})", names.text(u.dir))
                        }
                    };
                    let message = format!(
                        "`{}` links two owners of native library `{}`",
                        names.text(unit.krate),
                        names.text(name)
                    );
                    let note = format!("{} and {} both declare `links`", owner(other), owner(id));
                    return Err(vec![
                        Diagnostic::error("SR4030", message)
                            .note(note)
                            .help("use one package for this library in all dependencies of this crate"),
                    ]);
                }
            }
        }
        Ok(())
    }

    /// A compiler that reads a dependency's spans needs the same source map as that dependency.
    /// Units follow their inputs, so each linked library already knows whether it needs the map.
    async fn generated_sources(&mut self, cx: &mut Cx<'_>, units: &Units) -> Result<(), Failure> {
        if self.once || self.runs.is_empty() || self.compilers.iter().all(|compiler| compiler.release) {
            return Ok(());
        }
        let eligible: Vec<_> = {
            let names = cx.names().read();
            self.run_of
                .iter()
                .enumerate()
                .map(|(index, run)| {
                    run.is_some()
                        && self.incremental(units, &names, index)
                        && !project::remaps(units.codegen[units.units[self.twin(index)].codegen.index()].flags(&names))
                })
                .collect()
        };
        if !eligible.contains(&true) {
            return Ok(());
        }
        let paths = cx
            .get::<project::config::Machine>(&"generated-paths".to_owned())
            .await?;
        match paths.as_deref().unwrap_or(project::config::GENERATED_PATHS) {
            "canonical" => return Ok(()),
            "versioned" => {}
            value => {
                let message = format!("`generated-paths` takes `canonical` or `versioned`. It received `{value}`");
                return Err(vec![Diagnostic::error("SR1016", message)]);
            }
        }
        for (unit, own) in units.units.iter().zip(eligible) {
            let mapped = own
                || unit
                    .inputs
                    .iter()
                    .any(|input| matches!(input, Input::Link { unit, .. } if self.generated[unit.index()].1));
            self.generated.push((own, mapped));
        }
        Ok(())
    }

    /// The twin of each host library: the library of the target role of the same crate, with the
    /// same features, cfg, and settings, and inputs that are the same units or their twins. The plan gives a host library
    /// the `debug` and the `lto` of such a library when the host class defers its `debug`. A twin has the triple of the
    /// host, so a request for another triple has none. A host library lowers to the invocation of its twin, with the
    /// emit of its own mode,
    /// and an incremental twin gives it its slot. In a build, both thus have one key, and the host library needs its
    /// twin, so it takes the result of the twin (`needs`). In a check, the twin checks, so the two keys differ, as in
    /// Cargo. The host library keeps one key in each mode, so a check and a build share its compile. A host library
    /// links object code, so a twin emits it beside the bitcode that LTO reads ([`Lowering::shared`]). With no
    /// `--target`, Cargo also compiles one unit for both. With `--target <host>`, Cargo compiles two units with equal
    /// flags, and subrosa compiles one.
    fn twins(&mut self, units: &Units) {
        self.twins = vec![None; units.units.len()];
        self.shared = vec![false; units.units.len()];
        let library = |u: &Unit| u.kind == CrateKind::Lib && !u.harness;
        let mut targets: FastMap<(Sym, Sym, Sym), Vec<usize>> = FastMap::default();
        for (index, u) in units.units.iter().enumerate() {
            if u.role == Role::Target && library(u) {
                targets.entry((u.package, u.dir, u.krate)).or_default().push(index);
            }
        }
        // Units follow their inputs, so each input of a host library has its twin already.
        for (index, u) in units.units.iter().enumerate() {
            if u.role != Role::Host || !library(u) {
                continue;
            }
            let same = |a: &Input, b: &Input| match (*a, *b) {
                (
                    Input::Link { name, unit },
                    Input::Link {
                        name: other,
                        unit: twin,
                    },
                ) => name == other && self.twin(unit.index()) == twin.index(),
                (Input::Run(build), Input::Run(other)) => build == other,
                _ => false,
            };
            let twin = |other: &usize| {
                let t = &units.units[*other];
                (t.codegen, t.place, t.triple, &t.cfg) == (u.codegen, u.place, u.triple, &u.cfg)
                    && (t.features.iter().map(|feature| feature.0)).eq(u.features.iter().map(|feature| feature.0))
                    && t.inputs.len() == u.inputs.len()
                    && u.inputs.iter().zip(&t.inputs).all(|(a, b)| same(a, b))
            };
            let found = (targets.get(&(u.package, u.dir, u.krate)).into_iter().flatten()).find(|other| twin(other));
            if let Some(&other) = found {
                self.shared[other] = true;
            }
            self.twins[index] = found.map(|&other| u32::try_from(other).unwrap_or(u32::MAX));
        }
    }

    /// One run for each build script and each context that needs it: the triple, the settings, and the cfgs of the unit,
    /// or of its twin. A host library and its twin thus share the run of their build script.
    fn runs(&mut self, units: &Units) -> Result<(), Failure> {
        self.run_of = vec![None; units.units.len()];
        let mut members = FastMap::default();
        if !units.generators.is_empty() {
            for (id, unit) in Id::range(units.units.len()).zip(&units.units) {
                if unit.member() && unit.kind != CrateKind::Build {
                    members.entry(unit.package).or_insert_with(Vec::new).push(id);
                }
            }
        }
        for (program, owner, task) in &units.generators {
            let action = u32::try_from(units.units.len() + self.runs.len()).unwrap_or(u32::MAX);
            let consumers = owner
                .and_then(|package| members.get(&package))
                .map_or(&[][..], Vec::as_slice);
            for &id in consumers {
                let unit = &units.units[id.index()];
                if task.private()
                    && unit
                        .inputs
                        .iter()
                        .any(|input| matches!(input, Input::Run(exe) if exe == program))
                    && self.run_of[id.index()].replace(action).is_some()
                {
                    return Err(vec![Diagnostic::error(
                        "SR1003",
                        format!("task `{}` needs a second private output directory", task.name),
                    )]);
                }
            }
            self.runs
                .push((*program, consumers.first().copied().unwrap_or(*program)));
        }
        let mut contexts = FastMap::default();
        for (consumer, unit) in Id::range(units.units.len()).zip(&units.units) {
            let context = self.twins[consumer.index()].map_or(consumer, Id::from_raw);
            let settings = &units.units[context.index()];
            for input in &unit.inputs {
                if let Input::Run(build) = *input {
                    if units.units[build.index()].kind == CrateKind::Bin {
                        continue;
                    }
                    if self.run_of[consumer.index()].is_some() {
                        return Err(vec![Diagnostic::error(
                            "SR1003",
                            "a build script and a task both supply `OUT_DIR`",
                        )]);
                    }
                    let next = u32::try_from(units.units.len() + self.runs.len()).unwrap_or(u32::MAX);
                    let run = *contexts
                        .entry((build, settings.triple, settings.codegen, &settings.cfg))
                        .or_insert(next);
                    if run == next {
                        self.runs.push((build, context));
                    }
                    self.run_of[consumer.index()] = Some(run);
                }
            }
        }
        Ok(())
    }

    /// Facts, output names, and full compiles required by artifact edges, also in check mode. A unit of `checks` only
    /// checks, also in build mode.
    async fn artifacts(&mut self, cx: &mut Cx<'_>, units: &Units, checks: &[bool]) -> Result<(), Failure> {
        self.builds = (units.built().into_iter().zip(checks))
            .map(|(built, &checks)| built || self.mode == Mode::Build && !checks)
            .collect();
        for unit in &units.units {
            let sanitizer = self.sanitizer_of(unit);
            let held = |(triple, facts): &(Sym, Facts)| *triple == unit.triple && facts.sanitizer == sanitizer;
            let at = self.compiler_at(unit);
            let compiler = &mut self.compilers[at];
            if !compiler.facts.iter().any(held) {
                let triple = cx.names().read().text(unit.triple).to_owned();
                let key = (compiler.selection.clone(), triple, sanitizer);
                let facts = cx.get::<toolchain::Target>(&key).await?;
                compiler.facts.push((unit.triple, (*facts).clone()));
            }
            distinct_variables(units, &cx.names().read(), unit)?;
            for input in &unit.inputs {
                if let Input::File { unit: producer, .. } = *input {
                    let artifact = &units.units[producer.index()];
                    let at = self.compiler_at(artifact);
                    let compiler = &mut self.compilers[at];
                    if !(compiler.files.iter())
                        .any(|(triple, kind, _)| *triple == artifact.triple && *kind == artifact.kind)
                    {
                        let triple = cx.names().read().text(artifact.triple).to_owned();
                        let key = (compiler.selection.clone(), triple, artifact.kind);
                        let file = cx.get::<toolchain::ArtifactName>(&key).await?;
                        compiler.files.push((artifact.triple, artifact.kind, (*file).clone()));
                    }
                }
            }
            cx.cooperate().await;
        }
        Ok(())
    }

    /// What action `index` needs before it starts.
    #[must_use]
    pub fn needs(&self, units: &Units, index: usize) -> Vec<Need> {
        let mut needs = Vec::new();
        self.append_needs(units, index, &mut needs);
        needs
    }

    fn append_needs(&self, units: &Units, index: usize, needs: &mut Vec<Need>) {
        let (unit, run) = self.unit(index);
        let u = &units.units[unit];
        if run {
            needs.push(Need {
                action: u32::try_from(unit).unwrap_or(u32::MAX),
                artifact: Artifact::Executable,
            });
            for input in &u.inputs {
                if let Input::File { unit, .. } = *input {
                    needs.push(Need {
                        action: unit.raw(),
                        artifact: Artifact::File,
                    });
                }
            }
            // The runs of the packages with `links` that its context links give it `DEP_<links>_<key>`.
            let consumer = self.runs[index - units.units.len()].1;
            for input in &units.units[consumer.index()].inputs {
                if let Input::Link { unit: library, .. } = *input
                    && self.abi[self.package[library.index()] as usize].links.is_some()
                    && let Some(action) = self.run_of[library.index()]
                {
                    needs.push(Need {
                        action,
                        artifact: Artifact::Run,
                    });
                }
            }
            return;
        }
        for input in &u.inputs {
            match *input {
                Input::Link { unit: library, .. } => {
                    let proc_macro = units.units[library.index()].kind == CrateKind::ProcMacro;
                    let metadata = self.compiler(u).pipelined && !proc_macro && self.reads_metadata(units, unit);
                    needs.push(Need {
                        action: library.raw(),
                        artifact: if metadata {
                            Artifact::Metadata
                        } else {
                            Artifact::Library
                        },
                    });
                }
                Input::Run(_) => needs.extend(self.run_of[unit].map(|action| Need {
                    action,
                    artifact: Artifact::Run,
                })),
                Input::File { unit, .. } if u.kind != CrateKind::Build => needs.push(Need {
                    action: unit.raw(),
                    artifact: Artifact::File,
                }),
                // A test reads only the path of a binary. Only the run of a build script names an artifact file.
                Input::Exe(_) | Input::File { .. } => {}
            }
        }
        // A host library whose twin builds has the key of its twin, so it waits for the result of the twin and takes it
        // from the store. An incremental compile takes no claim, so without this need both would compile.
        if let Some(twin) = self.twins[unit].filter(|&twin| !self.checks(twin as usize)) {
            needs.push(Need {
                action: twin,
                artifact: Artifact::Library,
            });
        }
    }

    /// The symbolic key of an action with no pending artifact inputs.
    #[must_use]
    pub fn key<'a>(&'a self, units: &'a Units, names: &'a Interner, index: usize, needs: &[Need]) -> Option<Key<'a>> {
        (needs.is_empty()).then(|| self.invocation((units, names), index, None, None, None))
    }

    /// A plan can print a complete key when each input is known before execution.
    pub(crate) fn planned_key<'a>(
        &'a self,
        units: &'a Units,
        names: &'a Interner,
        index: usize,
        needs: &[Need],
    ) -> Option<Key<'a>> {
        self.key(units, names, index, needs)
            .filter(|_| !self.observes_native(units, names, index, |_| None))
    }

    /// Whether a build action needs native observations in addition to compiler dep-info.
    pub(crate) fn observes_native(
        &self,
        units: &Units,
        names: &Interner,
        index: usize,
        found: impl Fn(u32) -> Option<Arc<Found>>,
    ) -> bool {
        self.processes(units, names, index)
            || self.searches(units, names, index, found)
            || units.units[self.unit(index).0].kind == CrateKind::Ui
    }

    /// The invocation digest of an action: a sink for its invocation. An `Output` symbol encodes
    /// the action digest from `outputs` and the text after the symbol. That text names an output file. Empty text
    /// names the whole output directory. `found` gives what each run discovered.
    #[must_use]
    pub(crate) fn invocation<'a>(
        &'a self,
        (units, names): (&'a Units, &'a Interner),
        index: usize,
        outputs: Option<Outputs<'a>>,
        found: Option<Founds<'a>>,
        closures: Option<Closures<'a>>,
    ) -> Key<'a> {
        let compiler = self.compiler(&units.units[self.unit(index).0]);
        let mut e = Encoder::new(Domain::Invocation);
        e.digest(&compiler.identity);
        e.u64(crate::format::trace::OBSERVATION);
        if let Some(task) = units.generator(index) {
            e.tag(GENERATOR);
            e.str(&task.name);
            e.seq(&task.outputs, |e, file| e.str(file));
        }
        Key {
            e,
            lowering: self,
            compiler,
            units,
            names,
            outputs,
            found,
            closures,
        }
    }

    /// Whether action `index` can start processes. Includes build script runs, compiles that link, compiles that can
    /// load a proc macro or backend, and Clippy checks. Source directives can enable Cargo queries.
    pub(crate) fn processes(&self, units: &Units, names: &Interner, index: usize) -> bool {
        let (unit, run) = self.unit(index);
        run || (!self.checks(unit) && linked(&units.units[unit]))
            || self.expands[unit]
            || self.runs_clippy(unit)
            || self.backend(units, names, unit).is_some()
    }

    /// Whether action `index` links a final file that no compile or sr run reads. Includes
    /// binaries, tests, examples, benches, `cdylib`, and `staticlib`.
    pub(crate) fn final_link(&self, units: &Units, index: usize) -> bool {
        let (unit, run) = self.unit(index);
        let u = &units.units[unit];
        !run && !self.checks(unit) && linked(u) && !matches!(u.kind, CrateKind::ProcMacro | CrateKind::Build)
    }

    /// The execution contract of action `index`.
    #[must_use]
    pub fn contract(&self, units: &Units, names: &Interner, index: usize) -> Contract {
        let dir = names.text(units.units[self.unit(index).0].dir);
        Contract {
            reads: format!("{}{dir}", slash(dir)),
            processes: self.processes(units, names, index),
            uncached: (self.listing(units, index) == Some(Listing::None))
                .then_some(UNLISTED)
                .or_else(|| self.slot_unit(units, names, index).map(|_| INCREMENTAL)),
        }
    }
}

/// SR1006 when two artifact files of `unit` share a variable under the rule of the host for variable names. The
/// consumer could then read the wrong file.
fn distinct_variables(units: &Units, names: &Interner, unit: &Unit) -> Result<(), Failure> {
    let variables = artifact_variables(units, names, unit);
    for (at, (name, _, producer)) in variables.iter().enumerate() {
        let shared =
            (variables.iter().take(at)).find(|(known, _, other)| other != producer && same_variable(known, name));
        if let Some((.., other)) = shared {
            let [first, second] = [other, producer].map(|file| {
                let file = &units.units[file.index()];
                let (krate, package) = (names.text(file.krate), names.text(file.package));
                format!("`{}:{krate}` of `{package}`", file.kind.as_str())
            });
            return Err(vec![
                Diagnostic::error("SR1006", format!("artifact files share the variable `{name}`"))
                    .note(format!("`{}` takes {first} and {second}", names.text(unit.package)))
                    .help("use distinct dependency aliases for these files"),
            ]);
        }
    }
    Ok(())
}

/// The invocation digest of an action: the sink hashes each part as lowering writes it.
pub struct Key<'a> {
    e: Encoder<Hashing>,
    lowering: &'a Lowering,
    compiler: &'a toolchain::lower::Compiler,
    units: &'a Units,
    names: &'a Interner,
    outputs: Option<Outputs<'a>>,
    found: Option<Founds<'a>>,
    closures: Option<Closures<'a>>,
}

impl std::fmt::Debug for Key<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Key").finish_non_exhaustive()
    }
}

impl Key<'_> {
    /// The digest.
    #[must_use]
    pub fn finish(mut self) -> B3 {
        self.e.tag(END);
        self.e.finish()
    }

    /// A private check needs a result that proved its reads under the same saved workspace and draft rules. The key
    /// holds no path of the private copy, so each copy of one saved workspace shares the result of an equal action.
    /// The check of a rename shares the results of the saved workspace itself, so it takes no such key.
    pub(crate) fn candidate(&mut self, saved: &Path, document: Option<&Path>) {
        self.e.tag(CANDIDATE);
        self.e.bytes(&native::bytes(saved.as_os_str()));
        self.e
            .option(document.as_ref(), |e, path| e.bytes(&native::bytes(path.as_os_str())));
    }

    /// An operating-system update can replace libraries in the shared image cache.
    pub(crate) fn backend_host(
        &mut self,
        boot: &str,
        env: &[(std::ffi::OsString, std::ffi::OsString)],
        library: &Path,
    ) {
        self.e.tag(BACKEND_HOST);
        self.e.str(boot);
        self.e.bytes(&native::bytes(library.as_os_str()));
        for (name, value) in env {
            if name.to_str().is_some_and(|name| {
                matches!(name, "HOME" | "GLIBC_TUNABLES") || name.starts_with("LD_") || name.starts_with("DYLD_")
            }) {
                self.e.bytes(&native::bytes(name));
                self.e.bytes(&native::bytes(value));
            }
        }
    }

    /// Binds the absolute package path that rustc can embed through `file!()`.
    pub(crate) fn external_package(&mut self, dir: &Path) {
        self.e.tag(EXTERNAL_PACKAGE);
        self.e.bytes(&native::bytes(dir.as_os_str()));
    }

    /// A generated source can embed its immutable directory name through `file!()`.
    pub(crate) fn generated_directory(&mut self, dir: &str) {
        self.e.tag(GENERATED_DIRECTORY);
        self.e.str(dir);
    }

    /// A script can enumerate its environment. An earlier run cannot record a name added later.
    pub(crate) fn script_variable(&mut self, name: &std::ffi::OsStr) {
        self.e.tag(SCRIPT_VARIABLE);
        self.e.bytes(&native::bytes(name));
    }

    /// Keys the code that a build script or procedural macro loads from this Rust dynamic library.
    pub(crate) fn loads(&mut self, library: Id<Unit>) {
        if let Some(outputs) = self.outputs {
            self.lowering
                .file(self.units, self.names, library.index(), false, |parts| {
                    if !matches!(parts.last().copied(), Some(".rlib" | ".rmeta")) {
                        let file = parts.concat();
                        self.e.tag(LOADED);
                        self.e.str(&file);
                        self.e.digest(&outputs(library.raw(), &file));
                    }
                });
        }
    }

    fn value(&mut self, value: Arg<'_>) {
        match value {
            Arg::Text(text) => {
                self.e.tag(0);
                self.e.str(text);
            }
            Arg::At { before, at, after } => {
                self.e.tag(1);
                self.e.str(before);
                self.e.str(at.name());
                match at {
                    Symbol::Exe(bin) => self.e.str(self.names.text(self.units.units[bin.index()].krate)),
                    Symbol::File(unit) => self.e.digest(&self.units.units[unit.index()].id),
                    Symbol::Taken(action) => self.e.digest(&self.units.units[action as usize].id),
                    Symbol::Clippy => {
                        if let Some(driver) = &self.compiler.clippy {
                            self.e.digest(driver);
                        }
                    }
                    Symbol::Collector => {
                        if let Some(key) = &self.compiler.collector {
                            self.e.digest(key);
                        }
                    }
                    Symbol::Closure(unit) => self.closure(unit),
                    Symbol::Output(action) | Symbol::Link(action) => {
                        if let Some(outputs) = self.outputs {
                            self.e.digest(&outputs(action, after));
                        }
                    }
                    _ => {}
                }
                self.e.str(after);
            }
        }
    }

    /// Keys the libraries that the search path supplies beyond the direct externs. With `closures`, it keys the closure
    /// digest of each library that the unit links. Otherwise it keys each library file in the order of unit IDs, so
    /// another package selection keeps the key.
    fn closure(&mut self, unit: Id<Unit>) {
        let Some(outputs) = self.outputs else {
            return;
        };
        let u = &self.units.units[unit.index()];
        let metadata = self.lowering.reads_metadata(self.units, unit.index());
        if let Some(closures) = self.closures {
            let digests: Vec<B3> = (u.inputs.iter())
                .filter_map(|input| match *input {
                    Input::Link { unit: library, .. } => Some(closures(library.raw(), metadata)),
                    Input::File { .. } | Input::Run(_) | Input::Exe(_) => None,
                })
                .collect();
            self.e.seq(&digests, |e, digest| e.digest(digest));
            return;
        }
        let mut libraries: Vec<_> = self
            .units
            .libraries(unit.index())
            .iter()
            .filter(|&library| {
                !u.inputs
                    .iter()
                    .any(|input| matches!(input, Input::Link { unit, .. } if *unit == library))
            })
            .collect();
        // A host library with a twin takes the ID of its twin.
        let id = |library: Id<Unit>| *self.units.units[self.lowering.twin(library.index())].id.as_bytes();
        libraries.sort_unstable_by_key(|&library| id(library));
        let mut file = String::new();
        self.e.seq(&libraries, |e, &library| {
            self.lowering
                .file(self.units, self.names, library.index(), metadata, |parts| {
                    file.clear();
                    for part in parts {
                        file.push_str(part);
                    }
                    e.str(&file);
                    e.digest(&outputs(library.raw(), &file));
                });
        });
    }
}

impl Sink for Key<'_> {
    fn backend(&mut self, identity: &B3, file: &B3) {
        self.e.tag(BACKEND);
        self.e.digest(identity);
        self.e.digest(file);
    }

    fn library(&mut self, digest: &B3) {
        self.e.tag(LIBRARY);
        self.e.digest(digest);
    }

    fn program(&mut self, program: Arg<'_>) {
        self.value(program);
    }

    fn dir(&mut self, dir: Arg<'_>) {
        self.value(dir);
    }

    fn arg(&mut self, arg: Arg<'_>) {
        self.e.tag(ARGUMENT);
        self.value(arg);
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        self.e.tag(VARIABLE);
        self.e.str(name);
        self.value(value);
    }

    /// No invocation holds the variable. The dep-info of a compile keys it when the compile reads it, and the run of
    /// a build script keys each variable that it gets.
    fn unkeyed(&mut self, _: &str, _: Option<&str>) {}

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.found?(run)
    }
}
