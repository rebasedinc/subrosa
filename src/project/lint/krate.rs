//! One crate as rsc reads it for the rules of the pinned Clippy, with the inputs of its last check. Each client reads
//! this one record, so its rules, ranges, levels and proposals agree. Clippy decides the project: a finding here fails
//! no check, fulfills no expectation and authorizes no write.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use rsc_lint::{
    Level,
    clippy::{
        LevelLimit,
        config::ClippyConfig,
        verified::{self, Package},
    },
    resolve::{Crate, Input},
};
use rsc_syntax::{NodeKind, SyntaxNode};

use super::{
    Cx, Edition, Failure, Load, Query, Root, RustSources,
    catalog::{Catalog, Setting, Settings},
    check_error,
    compare::member_config,
    level_name, normal, slashed, syntax,
};
use crate::{
    digest::B3,
    engine::{At, Engine, Reads, Value},
    exec::{self, Given},
    format::{
        events::{End, Kind},
        rustc::Span,
        state::persist,
    },
    plan::{self, Lowered, Place, Plan},
    project::{CLIPPY, CrateKind, rust_source},
    sys::rt,
    toolchain::{Mode, lower::ordered_lints},
};

/// The lint of rustc that rsc also decides from source alone.
const UNREACHABLE_PUB: &str = "unreachable_pub";
/// The applicability of an edit that rustc calls safe.
const SAFE: &str = "MachineApplicable";
/// One crate loads a file at most this number of times. rustc refuses a cycle of modules, which would load it forever.
const LOADS: u32 = 64;

/// Each input but the sources. Equal crates of two requests share one record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inputs {
    /// The directory of the member below the root, and the crate root below that directory.
    dir: PathBuf,
    path: PathBuf,
    edition: Edition,
    /// The libraries, by the names that the code uses, and their macros that take the arguments of `format_args!`.
    externs: Vec<String>,
    macros: Vec<String>,
    cfg: Vec<(String, Option<String>)>,
    /// Whether `cfg` holds each option. A build script or a flag can set more, so a custom name then stays undecided.
    complete: bool,
    /// The minor and the patch number of the minimum Rust 1.x version.
    minimum: (u32, u32),
    /// The configuration of Clippy, below the root.
    config: Option<String>,
    /// The Clippy settings in compiler order, then that of `unreachable_pub`.
    levels: Vec<Setting>,
    visibility: Option<Setting>,
}

persist!(Inputs {
    dir,
    path,
    edition,
    externs,
    macros,
    cfg,
    complete,
    minimum,
    config,
    levels,
    visibility
});

#[derive(Debug)]
pub(crate) struct Report {
    /// What rsc cannot decide in this crate. A missing finding proves nothing, because rsc does not run each rule of Clippy.
    pub(crate) partial: Option<String>,
    pub(crate) files: Vec<Checked>,
}

/// A module file below the root, and the digest of the bytes that hold each range.
#[derive(Debug)]
pub(crate) struct Checked {
    pub(crate) path: PathBuf,
    pub(crate) digest: B3,
    pub(crate) findings: Vec<Finding>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Finding {
    pub(crate) range: (usize, usize),
    pub(crate) rule: String,
    /// The level after each source attribute: `warn`, `deny` or `forbid`.
    pub(crate) level: String,
    pub(crate) message: String,
    /// Each proposed edit: its range, its applicability and its text. Only [`super::edits`] authorizes a write.
    pub(crate) edits: Vec<((usize, usize), String, String)>,
}

persist!(Report { partial, files });
persist!(Checked { path, digest, findings });
persist!(Finding {
    range,
    rule,
    level,
    message,
    edits
});

/// Each path below the root that the crate asks for, in normal form, with its bytes. `None` for no file.
type Sources = BTreeMap<PathBuf, Option<(B3, Arc<rt::Bytes>)>>;

/// The macros of the package at the key directory that Clippy reads as calls of `format_args!`, such as `info` of `log`.
pub(crate) struct FormatMacros;

impl Query for FormatMacros {
    const NAME: &'static str = "FormatMacros";
    type Key = PathBuf;
    type Value = Vec<String>;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Vec<String>, Failure> {
        let mut macros = Vec::new();
        for (_, path) in cx.get::<RustSources>(dir).await?.iter() {
            macros.extend(rust_source(cx, path, |source| verified::format_macros(source.as_bytes())).await?);
        }
        Ok(macros)
    }
}

pub(crate) struct CrateLint;

impl Query for CrateLint {
    const NAME: &'static str = "LintCrate";
    type Key = (Arc<Path>, Inputs);
    type Value = Report;

    async fn compute(cx: &mut Cx<'_>, (root, inputs): &Self::Key) -> Result<Report, Failure> {
        let config = match &inputs.config {
            Some(path) => cx.read(&root.join(path)).await?,
            None => None,
        };
        let mut sources = Sources::new();
        // Each other pass adds a path that `sources` lacks, and only a file that exists names more of them.
        loop {
            let size = sources.values().flatten().map(|(_, bytes)| bytes.len()).sum();
            let (inputs, config) = (inputs.clone(), config.clone());
            let work = move || {
                let config: &[u8] = config.as_deref().map_or(&[], |bytes| bytes);
                let answer = check(&inputs, config, &sources);
                (sources, answer)
            };
            let (held, answer) = cx.compute(size, work).await;
            sources = held;
            match answer? {
                Ok(report) => return Ok(report),
                Err(missing) => {
                    for path in missing {
                        let source = cx.take_hashed(&root.join(&path)).await?;
                        sources.insert(path, source);
                    }
                }
            }
        }
    }
}

/// The report, or each path that `sources` lacks.
fn check(inputs: &Inputs, config: &[u8], sources: &Sources) -> Result<Result<Report, Vec<PathBuf>>, Failure> {
    let [externs, macros] =
        [&inputs.externs, &inputs.macros].map(|names| names.iter().map(String::as_str).collect::<Vec<_>>());
    let input = Input {
        edition: syntax(inputs.edition),
        crates: &externs,
        cfg: &|name, value| inputs.holds(name, value),
    };
    let place = |path: &str| normal(&inputs.dir.join(path));
    let (mut missing, mut loads) = (Vec::new(), BTreeMap::new());
    let facts = Crate::read(&slashed(&inputs.path), &input, &mut |path| {
        let path = place(path);
        let Some(source) = sources.get(&path) else {
            missing.push(path);
            return None;
        };
        let load = loads.entry(path).or_insert(0);
        *load += 1;
        source.as_ref().filter(|_| *load <= LOADS).map(|(_, bytes)| &bytes[..])
    });
    if !missing.is_empty() {
        return Ok(Err(missing));
    }
    let packages = vec![(String::new(), inputs.levels.clone())];
    let catalog = Catalog::read(&[], &packages)?;
    let scope = catalog.scopes.first().expect("one package gives one scope");
    let effective = |setting: Option<&Setting>| match setting.map(|setting| setting.1.as_str()) {
        None => Ok(None),
        Some("force-warn") => Ok(Some(Level::Warn)),
        Some(text) => super::level(text).map(Some),
    };
    let mut levels = BTreeMap::new();
    for row in catalog.rows(scope) {
        if let Some(level) = effective(scope.project(row.entry))? {
            levels.insert(row.entry.name, level);
        }
    }
    let visibility = scope.compiler_setting(inputs.visibility.as_ref(), "allow");
    let visibility = effective(visibility)?.unwrap_or(Level::Allow);
    // The driver applies the cap after each source attribute.
    let cap = effective(scope.limiter(LevelLimit::Cap))?.unwrap_or(Level::Forbid);
    let package = Package {
        minor: inputs.minimum.0,
        patch: inputs.minimum.1,
        config: &ClippyConfig::read(config).0,
        crates: &externs,
        macros: &macros,
    };
    let mut partial = (facts.partial()).map(|cause| format!("rsc cannot decide each {cause} of the crate"));
    let paths: Vec<&str> = facts.files().map(|(path, _)| path).collect();
    let mut files: BTreeMap<&str, Vec<Finding>> = paths.iter().map(|&path| (path, Vec::new())).collect();
    let rules = verified::check_crate(&facts, &package, |entry| {
        levels.get(entry.name).copied().unwrap_or(entry.default)
    });
    // rsc reads the level of a rustc lint from no attribute. One that can change it leaves the lint to the compiler.
    let named = |lint: &str| {
        let names = |node: SyntaxNode<'_>| {
            node.kind() == NodeKind::Attribute && String::from_utf8_lossy(node.text()).contains(lint)
        };
        (facts.files()).any(|(_, tree)| tree.root().descendants().any(names))
    };
    let mut unreachable = Vec::new();
    if named(UNREACHABLE_PUB) || visibility != Level::Allow && named("warnings") {
        partial.get_or_insert_with(|| format!("rsc reads no level of `{UNREACHABLE_PUB}` from an attribute"));
    } else if visibility != Level::Allow {
        unreachable = verified::unreachable_pub(&facts);
    }
    let unreachable = (unreachable.into_iter()).map(|(file, report)| (file, Ok((visibility, report.finding))));
    for (file, found) in rules.into_iter().chain(unreachable) {
        let (level, hit) = match found {
            Ok(found) => found,
            Err(error) => {
                let (range, reason) = check_error(error);
                partial.get_or_insert_with(|| format!("{} at {range:?} — {reason}", paths[file]));
                continue;
            }
        };
        files.entry(paths[file]).or_default().push(Finding {
            range: (hit.range.start, hit.range.end),
            rule: hit.rule.to_owned(),
            level: level_name(if level as u8 > cap as u8 { cap } else { level }).to_owned(),
            message: hit.message.to_string(),
            edits: (hit.edits().into_iter())
                .map(|(range, applicability, text)| ((range.start, range.end), applicability.to_owned(), text))
                .collect(),
        });
    }
    let files = files.into_iter().filter_map(|(path, mut findings)| {
        findings.sort();
        let path = place(path);
        let digest = sources.get(&path)?.as_ref()?.0;
        Some(Checked { path, digest, findings })
    });
    let files = files.collect();
    Ok(Ok(Report { partial, files }))
}

impl Inputs {
    /// Whether rustc sets this option for the crate. `None` for a custom name that a script or a flag can also set.
    fn holds(&self, name: &str, value: Option<&str>) -> Option<bool> {
        let set = (self.cfg.iter()).any(|(key, given)| key == name && given.as_deref() == value);
        let owned = name.starts_with("target_")
            || matches!(
                name,
                "feature" | "test" | "debug_assertions" | "panic" | "proc_macro" | "unix" | "windows"
            );
        (set || owned || self.complete).then_some(set)
    }
}

/// One crate of the last check: the index of its unit in the plan, its root below the project, and its result.
#[derive(Debug)]
pub(crate) struct Found {
    pub(crate) unit: usize,
    pub(crate) source: PathBuf,
    pub(crate) report: Value<Report>,
}

/// What rsc finds in each crate that the last check of `root` gave to Clippy, without its test harness. The features,
/// the `cfg` and the libraries come from that check, and the sources and the lint levels are those of now. This starts no
/// compiler, so it is empty before the first check.
pub(crate) async fn reports(runtime: &rt::Context, engine: &mut Engine, root: &Root) -> Result<Vec<Found>, Failure> {
    let checked = engine.keys::<Lowered>();
    let last = (checked.into_iter()).find(|(at, request, mode)| at == root && *mode == Mode::Check && !request.once);
    let Some(key) = last else { return Ok(Vec::new()) };
    // These take no verification: an edit can select another toolchain, and its plan starts its compiler.
    let units = engine.saved::<Plan>(runtime, &Plan::key(root, &key.1, key.2)).await;
    let lowering = engine.saved::<Lowered>(runtime, &key).await;
    let (Some(units), Some(lowering)) = (units, lowering) else {
        return Ok(Vec::new());
    };
    let store = engine.shared_store().unwrap_or(&root.dir).to_path_buf();
    let cx = &mut At { runtime, engine };
    let (outline, settings) = (cx.get::<Load>(root).await?, cx.get::<Settings>(root).await?);
    let mut keys: Vec<(usize, <CrateLint as Query>::Key)> = Vec::new();
    for (index, unit) in units.units.iter().enumerate() {
        // A build after the check can replace the plan alone. The package at the index then has no such crate.
        let abi = (lowering.package.get(index)).and_then(|&package| lowering.abi.get(package as usize));
        let linted =
            abi.is_some_and(|abi| lowering.runs_clippy(index) && abi.crates.contains(&(unit.kind, unit.krate)));
        let program = !matches!(
            unit.kind,
            CrateKind::Test | CrateKind::Bench | CrateKind::Ui | CrateKind::Fuzz
        );
        let Some(facts) = (lowering.target_facts(unit)).filter(|_| linted && program && !unit.harness) else {
            continue;
        };
        let codegen = &units.codegen[unit.codegen.index()];
        // The probe has the defaults of the target. The profile of the unit sets these two.
        let mut cfg: Vec<_> = (facts.cfg.iter())
            .filter(|(name, _)| !matches!(&**name, "debug_assertions" | "panic"))
            .cloned()
            .collect();
        let alone = |name: &str| (name.to_owned(), None);
        cfg.extend(codegen.debug_assertions.then(|| alone("debug_assertions")));
        cfg.extend(codegen.panic.map(|panic| ("panic".to_owned(), Some(panic.to_owned()))));
        cfg.extend((unit.kind == CrateKind::ProcMacro).then(|| alone("proc_macro")));
        let (dir, path, links) = {
            let names = cx.names().read();
            let text = |name| names.text(name).to_owned();
            cfg.extend((unit.features.iter()).map(|&(name, _)| ("feature".to_owned(), Some(text(name)))));
            cfg.extend(unit.cfg.iter().map(|&name| alone(names.text(name))));
            let link = |input: &plan::Input| {
                let plan::Input::Link { name, unit } = *input else {
                    return None;
                };
                let library = &units.units[unit.index()];
                let base = match library.place {
                    Place::Member | Place::Path => &*root.dir,
                    Place::Store { .. } | Place::Git { .. } => &store,
                };
                Some((text(name), base.join(names.text(library.dir))))
            };
            let links: Vec<(String, PathBuf)> = unit.inputs.iter().filter_map(link).collect();
            (PathBuf::from(text(unit.dir)), PathBuf::from(text(unit.path)), links)
        };
        let (mut externs, mut macros) = (Vec::with_capacity(links.len()), Vec::new());
        for (name, package) in links {
            let marked = cx.get::<FormatMacros>(&package).await?;
            macros.extend(marked.iter().map(|marked| format!("{name}::{marked}")));
            externs.push(name);
        }
        // An edit can remove the member before the next check.
        let levels = (settings.iter()).find(|(name, _)| dir == Path::new(if name == "." { "" } else { name }));
        let Some((_, levels)) = levels else { continue };
        let package = super::package(cx, root, &dir).await?;
        let mut version = package.rust_version.as_deref().unwrap_or_default().split('.');
        let stated = version.next() == Some("1");
        let mut number = || version.next()?.parse().ok();
        let minimum = (number().filter(|_| stated).unwrap_or(u32::MAX), number().unwrap_or(0));
        let config = match member_config(cx, root, &dir).await? {
            None => (CLIPPY.at_root(cx, &root.dir).await?)
                .and_then(|path| Some(slashed(path.strip_prefix(&root.dir).ok()?))),
            nearest => nearest,
        };
        let visibility = ordered_lints(&outline.settings.lints, &package.lints, package.apart, true)
            .into_iter()
            .rfind(|lint| lint.tool.is_none() && lint.name.replace('-', "_") == UNREACHABLE_PUB)
            .map(|lint| (UNREACHABLE_PUB.to_owned(), lint.level.to_owned(), String::new()));
        let inputs = Inputs {
            dir,
            path,
            edition: unit.edition,
            externs,
            macros,
            cfg,
            complete: codegen.rustflags.is_empty()
                && !(unit.inputs.iter()).any(|input| matches!(input, plan::Input::Run(_))),
            minimum,
            config,
            levels: levels.clone(),
            visibility,
        };
        // Two units of one crate can differ only in the libraries that they link.
        if keys.iter().all(|(_, (_, other))| *other != inputs) {
            keys.push((index, (Arc::clone(&root.dir), inputs)));
        }
    }
    let mut found = Vec::with_capacity(keys.len());
    for (unit, key) in keys {
        let report = cx.get::<CrateLint>(&key).await?;
        let source = key.1.dir.join(&key.1.path);
        found.push(Found { unit, source, report });
    }
    Ok(found)
}

/// How many findings rsc and the compiler share, and each one, with its file, that only one of them gives.
#[derive(Debug)]
pub(crate) struct Compared {
    pub(crate) agreed: usize,
    pub(crate) native: Vec<(String, Finding)>,
    pub(crate) compiler: Vec<(String, Finding)>,
}

impl Report {
    /// Compares each finding with the diagnostics that `build` gave for the unit `unit`: the rule, the file, the range,
    /// the level, the message and each safe edit. `None` when the compile of that unit did not reach its lints. A warm
    /// build has no event, so `passed` decides it.
    pub(crate) fn compare(&self, unit: usize, build: &exec::Report, passed: bool) -> Option<Compared> {
        let files: Vec<String> = self.files.iter().map(|file| slashed(&file.path)).collect();
        let given: Vec<(&Given, Span, String)> = (build.rendered.iter())
            .filter_map(|given| {
                let span = given.reported.primary()?;
                let file = slashed(&normal(Path::new(&span.file)));
                files.contains(&file).then_some((given, span, file))
            })
            .collect();
        let mut events = (build.log.events.iter().rev()).filter(|event| event.action as usize == unit);
        let end = events.find_map(|event| match event.kind {
            Kind::End(end, _) => Some(end),
            _ => None,
        });
        let reached = match end {
            None => passed,
            Some(End::Ran | End::Reused) => true,
            Some(End::Skipped) => false,
            // An error with no code or with a code such as E0308 stops a compile before its lints.
            Some(End::Failed) => {
                let mut errors = given.iter().filter(|(given, ..)| given.reported.is_error()).peekable();
                let lint = |given: &Given| given.reported.code().is_some_and(|code| !code.starts_with('E'));
                errors.peek().is_some() && errors.all(|(given, ..)| lint(given))
            }
        };
        if !reached {
            return None;
        }
        // Two crates can share a file. The build then keeps an equal diagnostic only for the first of them.
        let mut compiler: Vec<(bool, String, Finding)> = (given.into_iter())
            .filter_map(|(given, span, file)| Some((given.action as usize == unit, file, stated(given, &span)?)))
            .collect();
        let (mut agreed, mut native) = (0, Vec::new());
        for (file, checked) in files.iter().zip(&self.files) {
            for hit in &checked.findings {
                let equal = |(_, path, found): &(bool, String, Finding)| {
                    let safe = hit.edits.iter().filter(|(_, applicability, _)| applicability == SAFE);
                    path == file
                        && (hit.range, &hit.rule, &hit.message) == (found.range, &found.rule, &found.message)
                        && (hit.level == "warn") == (found.level == "warn")
                        && safe.eq(&found.edits)
                };
                match compiler.iter().position(equal) {
                    Some(at) => {
                        compiler.remove(at);
                        agreed += 1;
                    }
                    None => native.push((file.clone(), hit.clone())),
                }
            }
        }
        compiler.retain(|(own, ..)| *own);
        let compiler = compiler.into_iter().map(|(_, file, found)| (file, found)).collect();
        Some(Compared {
            agreed,
            native,
            compiler,
        })
    }
}

/// The finding of the compiler in `given`, whose primary range is `at`. rsc states the rules of Clippy and one lint of
/// rustc. It takes part in no other diagnostic.
fn stated(given: &Given, at: &Span) -> Option<Finding> {
    let reported = &given.reported;
    let rule = (reported.code()).filter(|code| code.starts_with("clippy::") || *code == UNREACHABLE_PUB)?;
    let offset = |offset: u64| usize::try_from(offset).unwrap_or(usize::MAX);
    let range = |span: &Span| (offset(span.start), offset(span.end));
    let denied = given.denied || reported.is_error();
    Some(Finding {
        range: range(at),
        rule: rule.to_owned(),
        level: if denied { "deny" } else { "warn" }.to_owned(),
        message: reported.message(),
        edits: (reported.proposals().into_iter().flatten())
            .map(|edit| (range(&edit.span), SAFE.to_owned(), edit.replacement))
            .collect(),
    })
}
