//! One crate as rsc reads it for the rules of the pinned Clippy, with the inputs of its last check. Each client reads
//! this one record, so its rules, ranges, levels and proposals agree. Clippy decides the project: a finding here fails
//! no check and fulfills no expectation. Only [`super::edits`] takes the proof of an edit.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use rsc_lint::{
    Level,
    analysis::{outline, store::Store, typed},
    clippy::{
        LevelLimit,
        config::{ClippyConfig, Severity},
        verified::{self, Package},
    },
};

use super::{
    Cx, Failure, Query, Root,
    catalog::{Catalog, Setting, Settings},
    check_error,
    compare::member_config,
    level_name, member, normal,
    record::{self, Code, File, Records, Run},
    slashed,
};
use crate::{
    digest::B3,
    engine::{At, Engine, Reads, Value},
    exec::{self, Built, Given},
    format::{
        events::{End, Kind},
        rustc::Span,
        state::persist,
    },
    plan::{Lowered, Plan, Units},
    project::{CLIPPY, CrateKind, Load},
    sys::rt,
    toolchain::{Lowering, Mode, lower::ordered_lints},
};

/// The lint of rustc that rsc also decides from source alone.
const UNREACHABLE_PUB: &str = "unreachable_pub";
/// The applicability of an edit that rustc calls safe.
const SAFE: &str = "MachineApplicable";

/// Each input but the sources. Equal crates of two requests share one record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inputs {
    code: Code,
    /// The minor and the patch number of the minimum Rust 1.x version.
    minimum: (u32, u32),
    /// The configuration of Clippy, below the root.
    config: Option<String>,
    /// The Clippy settings in compiler order, then that of `unreachable_pub`.
    levels: Vec<Setting>,
    visibility: Option<Setting>,
    /// Whether the crate is a library, so the check also gives its record.
    library: bool,
}

persist!(Inputs {
    code,
    minimum,
    config,
    levels,
    visibility,
    library
});

#[derive(Debug)]
pub(crate) struct Report {
    /// What rsc cannot decide in this crate. A missing finding proves nothing, because rsc does not run each rule of Clippy.
    pub(crate) partial: Option<String>,
    pub(crate) files: Vec<Checked>,
    /// Each other file that the crate reads, such as one that it includes, with its digest. One that its build script
    /// wrote has its absolute path.
    pub(super) others: Vec<(PathBuf, B3)>,
    /// The record of a library.
    pub(super) record: Option<B3>,
    /// The digest of the configuration of Clippy.
    config: B3,
}

/// A module file below the root, and the digest of the bytes that hold each range.
#[derive(Clone, Debug)]
pub(crate) struct Checked {
    pub(crate) path: PathBuf,
    pub(crate) digest: B3,
    pub(crate) findings: Vec<Finding>,
    /// Why the file has no finding.
    error: Option<String>,
    /// The function bodies that no other file sees, and the digest of the file without them.
    bodies: Vec<Range<usize>>,
    outline: B3,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Finding {
    pub(crate) range: (usize, usize),
    pub(crate) rule: String,
    /// The level after each source attribute: `warn`, `deny` or `forbid`.
    pub(crate) level: String,
    pub(crate) message: String,
    /// Each proposed edit: its range, its applicability and its text.
    pub(crate) edits: Vec<((usize, usize), String, String)>,
    /// The text of the one edit that keeps the behavior. It is another text than that of Clippy where Clippy loses a
    /// mutable borrow.
    pub(super) proved: Option<String>,
}

persist!(Report {
    partial,
    files,
    others,
    record,
    config
});
persist!(Checked {
    path,
    digest,
    findings,
    error,
    bodies,
    outline
});
persist!(Finding {
    range,
    rule,
    level,
    message,
    edits,
    proved
});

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
        let last = cx.previous::<Self>().await;
        let (inputs, store) = (inputs.clone(), record::shared(cx, root).to_owned());
        let work = move |load: &mut dyn FnMut(&Path) -> File| {
            let config: &[u8] = config.as_deref().map_or(&[], |bytes| bytes);
            let last = last.as_deref().filter(|last| last.config == B3::of(config));
            check(&inputs, config, &store, inputs.code.linked(&store), load, last)
        };
        let (mut report, record) = record::files(cx, root, work).await??;
        if let Some(record) = record {
            report.record = Some(record::save(cx, root, record).await?);
        }
        Ok(report)
    }
}

/// The level of each rule that a setting changes, and the highest level.
fn levels(inputs: &Inputs) -> Result<(BTreeMap<String, Level>, Level), Failure> {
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
            levels.insert(row.entry.name.to_owned(), level);
        }
    }
    if let Some(level) = effective(scope.compiler_setting(inputs.visibility.as_ref(), "allow"))? {
        levels.insert(UNREACHABLE_PUB.to_owned(), level);
    }
    // The driver applies the cap after each source attribute.
    let cap = effective(scope.limiter(LevelLimit::Cap))?.unwrap_or(Level::Forbid);
    Ok((levels, cap))
}

/// The findings of a crate, and the record of a library. `types` and `macros` are those of [`Code::linked`] for `store`.
/// `last` is an earlier check with equal inputs. A file whose bytes stay keeps its findings and needs only its outline,
/// while the outline of each other file stays too.
fn check(
    inputs: &Inputs,
    config: &[u8],
    store: &Path,
    (types, macros): (Store, Vec<String>),
    load: &mut dyn FnMut(&Path) -> File,
    last: Option<&Report>,
) -> Result<(Report, Option<record::Payload>), Failure> {
    let (levels, cap) = levels(inputs)?;
    let known = last.iter().flat_map(|last| &last.files);
    let known: BTreeMap<&Path, &Checked> = known.map(|file| (&*file.path, file)).collect();
    let digests = RefCell::new(BTreeMap::new());
    let kept = |path: &Path, digest: B3| known.get(path).copied().filter(|file| file.digest == digest);
    let text = |path: &Path| -> Option<Arc<dyn AsRef<[u8]>>> {
        let (digest, bytes) = load(path)?;
        digests.borrow_mut().insert(path.to_owned(), digest);
        match kept(path, digest) {
            Some(file) => Some(Arc::new(outline(&bytes, &file.bodies))),
            None => Some(bytes),
        }
    };
    let checked = inputs.code.read(store, types, text, |facts, code, types| {
        let (mut files, mut asked) = (BTreeMap::new(), BTreeSet::new());
        let (mut digests, mut bodies) = (digests.take(), code.bodies(facts));
        for (path, tree) in facts.files() {
            let place = inputs.code.place(path);
            // A file can have several trees.
            let Some(digest) = digests.remove(&place) else {
                continue;
            };
            let file = kept(&place, digest).cloned().unwrap_or_else(|| {
                asked.insert(path);
                let bodies = bodies.remove(path).unwrap_or_default();
                Checked {
                    path: place,
                    digest,
                    findings: Vec::new(),
                    error: None,
                    outline: B3::of(&outline(tree.source(), &bodies)),
                    bodies,
                }
            });
            files.insert(path, file);
        }
        let others: Vec<(PathBuf, B3)> = digests.into_iter().collect();
        let same = |file: &Checked| known.get(&*file.path).is_some_and(|last| last.outline == file.outline);
        if last
            .is_some_and(|last| last.others != others || last.files.len() != files.len() || !files.values().all(same))
        {
            return Err(Box::new(types));
        }
        let (settings, problems) = ClippyConfig::read(config);
        let macros: Vec<&str> = macros.iter().map(String::as_str).collect();
        let package = Package {
            minor: inputs.minimum.0,
            patch: inputs.minimum.1,
            config: &settings,
            crates: &inputs.code.crates(),
            macros: &macros,
            library: inputs.library.then_some(&inputs.code.name),
            harness: false,
        };
        let mut partial = (facts.partial()).map(|cause| format!("rsc cannot decide each {cause} of the crate"));
        let paths: Vec<&str> = facts.files().map(|(path, _)| path).collect();
        let error = problems.iter().find(|problem| problem.severity == Severity::Error);
        let (rules, types) = match (&inputs.config, error) {
            // The driver runs no lint after an error of its configuration.
            (Some(path), Some(error)) => {
                partial = Some(format!("{path} at {:?} — {}", error.range, error.message));
                (Vec::new(), typed::record(&inputs.code.name, code, types).ok())
            }
            _ => {
                let asked = |path: &str| asked.contains(path);
                verified::check_crate(facts, code, types, &package, asked, |entry| {
                    levels.get(entry.name).copied().unwrap_or(entry.default)
                })
            }
        };
        for (file, found) in rules {
            let Some(checked) = files.get_mut(paths[file]) else {
                continue;
            };
            match found {
                Ok((level, hit)) => checked
                    .findings
                    .push(finding(if level as u8 > cap as u8 { cap } else { level }, hit)),
                Err(error) => {
                    let (range, reason) = check_error(error);
                    checked.error = Some(format!("{} at {range:?} — {reason}", paths[file]));
                }
            }
        }
        let mut files: Vec<Checked> = files.into_values().collect();
        files.iter_mut().for_each(|file| file.findings.sort());
        partial = partial.or_else(|| files.iter().find_map(|file| file.error.clone()));
        let record = inputs.library.then(|| record::recorded(facts, types));
        let config = B3::of(config);
        let report = Report {
            partial,
            files,
            others,
            record: None,
            config,
        };
        Ok((report, record))
    });
    // An edit that another file can see needs each file.
    checked.or_else(|types| check(inputs, config, store, (*types, macros), load, None))
}

fn finding(level: Level, hit: verified::Finding) -> Finding {
    let mut finding = Finding {
        range: (hit.range.start, hit.range.end),
        rule: hit.rule.to_owned(),
        level: level_name(level).to_owned(),
        message: hit.message.to_string(),
        edits: (hit.edits.into_iter())
            .map(|(range, applicability, text)| ((range.start, range.end), applicability.to_owned(), text))
            .collect(),
        proved: None,
    };
    if let ([(.., text)], true) = (&finding.edits[..], hit.proved) {
        finding.proved = hit.correction.or_else(|| Some(text.clone()));
    }
    finding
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
    let store = engine.shared_store().unwrap_or(&root.dir).to_path_buf();
    // These take no verification: an edit can select another toolchain, and its plan starts its compiler.
    let units = engine.saved::<Plan>(runtime, &Plan::key(root, &key.1, key.2)).await;
    let lowering = engine.saved::<Lowered>(runtime, &key).await;
    let (Some(units), Some(lowering)) = (units, lowering) else {
        return Ok(Vec::new());
    };
    let built = (root.clone(), key.1.clone(), (key.2, store.clone()));
    let built = engine.saved::<Built>(runtime, &built).await;
    let script = |run| built.as_deref()?.script(run);
    let linted = |index: usize| {
        let unit = &units.units[index];
        // A build after the check can replace the plan alone. The package at the index then has no such crate.
        let abi = (lowering.package.get(index)).and_then(|&package| lowering.abi.get(package as usize));
        let program = !matches!(
            unit.kind,
            CrateKind::Test | CrateKind::Bench | CrateKind::Ui | CrateKind::Fuzz
        );
        program
            && !unit.harness
            && abi.is_some_and(|abi| lowering.runs_clippy(index) && abi.crates.contains(&(unit.kind, unit.krate)))
    };
    let linted: Vec<usize> = (0..units.units.len()).filter(|&index| linted(index)).collect();
    let cx = &mut At { runtime, engine };
    let plan = (&*units, &*lowering);
    let records = record::records(cx, root, plan, &store, linted.clone(), &script).await?;
    let mut keys: Vec<(usize, Inputs)> = Vec::new();
    for index in linted {
        let inputs = inputs(cx, root, plan, &records, index, &script).await?;
        // Two units of one crate can differ only in the libraries that they link.
        if let Some(inputs) = inputs.filter(|inputs| keys.iter().all(|(_, other)| other != inputs)) {
            keys.push((index, inputs));
        }
    }
    let mut found = Vec::with_capacity(keys.len());
    for (unit, inputs) in keys {
        let source = inputs.code.dir.join(&inputs.code.path);
        let report = cx.get::<CrateLint>(&(Arc::clone(&root.dir), inputs)).await?;
        found.push(Found { unit, source, report });
    }
    Ok(found)
}

/// What Clippy reads for the crate of unit `index`, but its sources. `records` and `script` are those of [`Code::of`].
/// `None` for a crate of no member of now.
pub(super) async fn inputs(
    cx: &mut impl Reads,
    root: &Root,
    plan: (&Units, &Lowering),
    records: &Records,
    index: usize,
    script: &impl Fn(u32) -> Option<Run>,
) -> Result<Option<Inputs>, Failure> {
    let code = Code::of(&cx.names().read(), plan, records, index, script);
    let Some(code) = code else { return Ok(None) };
    let dir = &*code.dir;
    // An edit can remove the member before the next check.
    let settings = cx.get::<Settings>(root).await?;
    let levels = (settings.iter()).find(|(name, _)| dir == Path::new(if name == "." { "" } else { name }));
    let Some((_, levels)) = levels else {
        return Ok(None);
    };
    let package = member(cx, root, dir).await?;
    let mut version = package.rust_version.as_deref().unwrap_or_default().split('.');
    let stated = version.next() == Some("1");
    let mut number = || version.next()?.parse().ok();
    let minimum = (number().filter(|_| stated).unwrap_or(u32::MAX), number().unwrap_or(0));
    let config = match member_config(cx, root, dir).await? {
        None => {
            (CLIPPY.at_root(cx, &root.dir).await?).and_then(|path| Some(slashed(path.strip_prefix(&root.dir).ok()?)))
        }
        nearest => nearest,
    };
    let outline = cx.get::<Load>(root).await?;
    let visibility = ordered_lints(&outline.settings.lints, &package.lints, package.apart, true)
        .into_iter()
        .rfind(|lint| lint.tool.is_none() && lint.name.replace('-', "_") == UNREACHABLE_PUB)
        .map(|lint| (UNREACHABLE_PUB.to_owned(), lint.level.to_owned(), String::new()));
    Ok(Some(Inputs {
        minimum,
        config,
        levels: levels.clone(),
        visibility,
        library: plan.0.units[index].kind == CrateKind::Lib,
        code,
    }))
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
        proved: None,
    })
}
