//! The record of each library that a crate links: the types that other crates can name, as rsc reads them from the source
//! of the library. A record is a note of the store, so each project and each worktree shares it. No record needs a build
//! of its library, and no edit of a function body changes one.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::{Path, PathBuf},
    sync::Arc,
};

use rsc_lint::{
    analysis::{self, store, typed},
    clippy::verified::format_macros,
    resolve::{
        Crate, Input,
        expand::{self, Expanded},
    },
};

use super::{Cx, Edition, Failure, Query, Root, normal, slashed, syntax};
use crate::{
    digest::B3,
    engine::{Reads, inputs::FileDigest},
    format::{
        cfg::{Class, class, setting},
        state::persist,
    },
    model::{Interner, Sym},
    plan::{Input as Linked, Place, Units},
    project::{CrateKind, cfgs},
    sys::{
        fs::{TYPE_NOTES, fetched, fetched_at, note_fetched},
        rt,
    },
    toolchain::{Lowering, lower},
};

/// One crate loads a file at most this number of times. rustc refuses a cycle of modules, which would load it forever.
const LOADS: u32 = 64;
/// The most threads that make records. They take no slot of the machine, as those of the native format check.
const THREADS: usize = 6;

/// What rustc compiles as one crate, but its sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Code {
    name: String,
    /// The package directory below the root or the store, and the crate root below that directory. A library of
    /// procedural macros has no crate root here, because it gives other crates no type.
    pub(super) dir: PathBuf,
    pub(super) path: PathBuf,
    edition: Edition,
    /// Each library by the name that the code uses, with its record. `None` for one that rsc cannot read.
    externs: Vec<(String, Option<B3>)>,
    cfg: Vec<(String, Option<String>)>,
    /// Whether `cfg` holds each custom option. The run of a build script can set more.
    custom: bool,
    /// Whether `cfg` holds each target feature. A flag can select another processor.
    features: bool,
}

persist!(Code {
    name,
    dir,
    path,
    edition,
    externs,
    cfg,
    custom,
    features
});

/// Each file that a crate asks for, below the base of the crate, with its digest and its bytes. `None` for no file.
pub(super) type Sources = BTreeMap<PathBuf, Option<(B3, Arc<rt::Bytes>)>>;

/// The libraries that a unit links, by the names that its code uses.
fn links(units: &Units, index: usize) -> impl Iterator<Item = (Sym, usize)> {
    units.units[index].inputs.iter().filter_map(|input| match *input {
        Linked::Link { name, unit } => Some((name, unit.index())),
        _ => None,
    })
}

impl Code {
    /// What rustc compiles for the unit `index`. `records` holds the record of each library, by its unit, and `script`
    /// gives the result of a run of a build script. `None` for a unit whose target has no facts.
    pub(super) fn of(
        names: &Interner,
        (units, lowering): (&Units, &Lowering),
        records: &BTreeMap<usize, B3>,
        index: usize,
        script: &impl Fn(u32) -> Option<Arc<lower::Found>>,
    ) -> Option<Self> {
        let unit = &units.units[index];
        let facts = lowering.target_facts(unit)?;
        let codegen = &units.codegen[unit.codegen.index()];
        let text = |name| names.text(name).to_owned();
        let alone = |name: &str| (name.to_owned(), None);
        // The probe has the defaults of the target. The profile of the unit sets these two.
        let mut cfg: Vec<_> = (facts.cfg.iter())
            .filter(|(name, _)| !matches!(&**name, "debug_assertions" | "panic"))
            .cloned()
            .collect();
        cfg.extend(lowering.runs_clippy(index).then(|| alone("clippy")));
        cfg.extend(codegen.debug_assertions.then(|| alone("debug_assertions")));
        cfg.extend(codegen.panic.map(|panic| ("panic".to_owned(), Some(panic.to_owned()))));
        cfg.extend((unit.kind == CrateKind::ProcMacro).then(|| alone("proc_macro")));
        cfg.extend(unit.harness.then(|| alone("test")));
        cfg.extend((unit.features.iter()).map(|&(name, _)| ("feature".to_owned(), Some(text(name)))));
        let run = lowering.run_of[index].map(script);
        let set = run.iter().flatten().flat_map(|found| &found.cfgs);
        let written = (unit.cfg.iter().map(|&cfg| names.text(cfg)))
            .chain(cfgs(codegen.flags(names)))
            .chain(set.clone().map(|part| &*part.text));
        cfg.extend((written.filter_map(setting)).map(|(name, value)| (name.to_owned(), value.map(str::to_owned))));
        Some(Self {
            name: text(unit.krate),
            dir: text(unit.dir).into(),
            path: text(unit.path).into(),
            edition: unit.edition,
            externs: links(units, index)
                .map(|(name, library)| (text(name), records.get(&library).copied()))
                .collect(),
            cfg,
            custom: !matches!(run, Some(None)) && set.clone().all(|part| part.at.is_none()),
            // rustc adds a feature to a Wasm crate that unwinds.
            features: codegen.rustflags.is_empty() && !facts.has("target_family", Some("wasm")),
        })
    }

    /// Whether rustc sets this option for the crate. `None` for an option that something else can also set.
    fn holds(&self, name: &str, value: Option<&str>) -> Option<bool> {
        let set = (self.cfg.iter()).any(|(key, given)| key == name && given.as_deref() == value);
        let known = match name {
            "target_feature" => self.features,
            // The probe of the target has the defaults of rustc, and the profile changes them.
            "overflow_checks" | "ub_checks" => false,
            _ => set || self.custom || class(name) != Class::Custom,
        };
        known.then_some(set)
    }

    /// The names of the libraries in the code.
    pub(super) fn crates(&self) -> Vec<&str> {
        self.externs.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// The path of a file of the crate below its base, in normal form.
    pub(super) fn place(&self, path: &str) -> PathBuf {
        normal(&self.dir.join(path))
    }

    /// What `work` makes of the crate as its files write it and of the code that its macros give, or each path that the
    /// host did not read yet. `source` gives the bytes of a path that it read, and `Some(None)` for no file.
    pub(super) fn read<'s, T>(
        &self,
        source: impl Fn(&Path) -> Option<Option<&'s [u8]>>,
        work: impl FnOnce(&Crate<'_>, &analysis::Source<'_>) -> T,
    ) -> Result<T, Vec<PathBuf>> {
        let crates = self.crates();
        let input = Input {
            edition: syntax(self.edition),
            crates: &crates,
            cfg: &|name, value| self.holds(name, value),
        };
        let (missing, mut loads) = (RefCell::new(Vec::new()), BTreeMap::new());
        let mut load = |path: &str| {
            // A library of procedural macros gives other crates no more than an empty one.
            if self.path.as_os_str().is_empty() {
                return Some(&[][..]);
            }
            let path = self.place(path);
            let Some(source) = source(&path) else {
                missing.borrow_mut().push(path);
                return None;
            };
            let load = loads.entry(path).or_insert(0);
            *load += 1;
            source.filter(|_| *load <= LOADS)
        };
        let root = slashed(&self.path);
        // A pass that lacks a file expands no macro.
        let expanded = Expanded::read("", &root, input, &mut load, || !missing.borrow().is_empty());
        let (facts, code) = match &expanded {
            Ok(expanded) => (expanded.written(), Some(expanded.facts())),
            Err(expand::Error::Cancelled) => return Err(missing.into_inner()),
            // The source alone gives the facts of a crate that is too large for the expansion or names a file two times.
            Err(_) => (Crate::read(&root, &input, &mut load), None),
        };
        let missing = missing.into_inner();
        if !missing.is_empty() {
            return Err(missing);
        }
        Ok(work(&facts, &analysis::Source::new(code.as_ref().unwrap_or(&facts))))
    }

    /// The types of the other crates from the records in `notes`, and each macro of a direct one that Clippy reads as a
    /// call of `format_args!`, such as `log::info`.
    pub(super) fn linked(&self, notes: &Path) -> (store::Store, Vec<String>) {
        let mut marked = BTreeMap::new();
        let mut read = |name: &str| {
            let mut note = fetched(notes, name, usize::MAX)?;
            let types = note.split_off(note.iter().position(|byte| *byte == b'\n')? + 1);
            marked.insert(name.to_owned(), String::from_utf8(note).ok()?);
            Some(types)
        };
        let mut types = store::Store::standard();
        let known = || (self.externs.iter()).filter_map(|(name, record)| Some((name, key(&(*record)?))));
        for (name, record) in known() {
            // A crate without its types is one that rsc does not know.
            if let Ok(root) = types.load(&record, &mut read) {
                types.know(&format!("crate {name}"), root);
            }
        }
        let macros = known().flat_map(|(name, record)| {
            let marked = marked.get(&record).map_or("", String::as_str);
            marked.split_whitespace().map(move |marked| format!("{name}::{marked}"))
        });
        let macros = macros.collect();
        (types, macros)
    }

    /// The record of the crate: a line with the names of its macros that Clippy reads as calls of `format_args!`, then
    /// its types.
    fn record<'s>(
        &self,
        notes: &Path,
        source: impl Fn(&Path) -> Option<Option<&'s [u8]>>,
    ) -> Result<Vec<u8>, Vec<PathBuf>> {
        self.read(source, |facts, code| {
            let macros: BTreeSet<String> = facts
                .files()
                .flat_map(|(_, tree)| format_macros(tree.source()))
                .collect();
            let mut record = macros.into_iter().collect::<Vec<_>>().join(" ").into_bytes();
            record.push(b'\n');
            // A type with too many levels leaves the crate without its types.
            record.extend(typed::record(&self.name, code, self.linked(notes).0).unwrap_or_default());
            record
        })
    }
}

/// The key of the note of a record, and the name by which another record names it.
fn key(record: &B3) -> String {
    record.hex().digits(64).to_string()
}

/// What `work` makes of the sources of a crate below `base`. `work` gives each path that the sources lack.
pub(super) async fn sources<T: Send + 'static>(
    cx: &mut Cx<'_>,
    base: &Path,
    work: impl Fn(&Sources) -> Result<T, Vec<PathBuf>> + Clone + Send + 'static,
) -> Result<T, Failure> {
    let mut sources = Sources::new();
    // Each other pass adds a path that `sources` lacks, and only a file that exists names more of them.
    loop {
        let size = sources.values().flatten().map(|(_, bytes)| bytes.len()).sum();
        let work = work.clone();
        let pass = move || {
            let answer = work(&sources);
            (sources, answer)
        };
        let (held, answer) = cx.compute(size, pass).await;
        sources = held;
        match answer {
            Ok(answer) => return Ok(answer),
            Err(missing) => {
                for path in missing {
                    let source = cx.take_hashed(&base.join(&path)).await?;
                    sources.insert(path, source);
                }
            }
        }
    }
}

/// The bytes of a path in `sources`, for [`Code::read`].
pub(super) fn bytes<'s>(sources: &'s Sources) -> impl Fn(&Path) -> Option<Option<&'s [u8]>> {
    |path| Some(sources.get(path)?.as_ref().map(|(_, bytes)| &bytes[..]))
}

/// The record of a library below the root of the project, whose sources an edit can change. The digest of the record names
/// it, so an edit that changes no public type changes no crate that links the library.
pub(crate) struct Record;

impl Query for Record {
    const NAME: &'static str = "LibraryRecord";
    type Key = (Arc<Path>, Code);
    type Value = B3;

    async fn compute(cx: &mut Cx<'_>, (root, code): &Self::Key) -> Result<B3, Failure> {
        let (code, area) = (code.clone(), notes(cx, root));
        let record = sources(cx, root, move |sources| code.record(&area, bytes(sources))).await?;
        let (name, area) = (B3::of(&record), notes(cx, root));
        // A sweep of the store can remove the note.
        let note = fetched_at(&area, &key(&name));
        let write = move || note_fetched(&area, &key(&name), &record);
        cx.runtime().blocking(usize::MAX, write).await;
        cx.renew::<FileDigest>(&note).await?;
        Ok(name)
    }
}

/// The notes that hold the records, for a computation of the project at `root`.
pub(super) fn notes(cx: &Cx<'_>, root: &Path) -> PathBuf {
    cx.store().unwrap_or(root).join(TYPE_NOTES)
}

type Job = Box<dyn FnOnce() + Send>;

/// The record of each library that the units `of` link, by its unit. The store gets each one that it lacks. A library has
/// none when the run of its build script changed its sources.
pub(super) async fn records(
    cx: &mut impl Reads,
    root: &Root,
    (units, lowering): (&Units, &Lowering),
    store: &Path,
    of: Vec<usize>,
    script: &impl Fn(u32) -> Option<Arc<lower::Found>>,
) -> Result<BTreeMap<usize, B3>, Failure> {
    let macros = |index: usize| units.units[index].kind == CrateKind::ProcMacro;
    let (mut next, mut needed) = (of, BTreeSet::new());
    while let Some(index) = next.pop() {
        let new = links(units, index).filter(|(_, library)| needed.insert(*library));
        next.extend(new.map(|(_, library)| library).filter(|library| !macros(*library)));
    }
    // Each level needs only records of the levels before it. A library comes after its inputs.
    let (mut depths, mut levels) = (BTreeMap::new(), Vec::new());
    for index in needed {
        let below = links(units, index)
            .filter_map(|(_, library)| depths.get(&library))
            .max();
        let depth = below.map_or(0, |depth| depth + 1);
        depths.insert(index, depth);
        if levels.len() == depth {
            levels.push(Vec::new());
        }
        levels[depth].push(index);
    }
    let (notes, build) = (store.join(TYPE_NOTES), crate::store::build());
    let mut records = BTreeMap::new();
    for level in levels {
        let mut jobs: Vec<Job> = Vec::new();
        for index in level {
            if lowering.run_of[index]
                .and_then(script)
                .is_some_and(|found| found.private)
            {
                continue;
            }
            let code = Code::of(&cx.names().read(), (units, lowering), &records, index, script);
            let Some(mut code) = code else { continue };
            if macros(index) {
                (code.path, code.externs, code.cfg) = Default::default();
            } else if matches!(units.units[index].place, Place::Member | Place::Path) {
                records.insert(index, *cx.get::<Record>(&(Arc::clone(&root.dir), code)).await?);
                continue;
            }
            // The directory of a package in the store names its sources.
            let record = B3::of(format!("{build} {code:?}").as_bytes());
            records.insert(index, record);
            if !fetched_at(&notes, &key(&record)).exists() {
                let (notes, base) = (notes.clone(), store.to_owned());
                jobs.push(Box::new(move || {
                    let mut sources: BTreeMap<PathBuf, Option<Vec<u8>>> = BTreeMap::new();
                    let text = loop {
                        match code.record(&notes, |path| Some(sources.get(path)?.as_deref())) {
                            Ok(text) => break text,
                            Err(missing) => sources.extend(missing.into_iter().map(|path| {
                                let bytes = fs::read(base.join(&path)).ok();
                                (path, bytes)
                            })),
                        }
                    };
                    note_fetched(&notes, &key(&record), &text);
                }));
            }
        }
        make(cx.runtime(), jobs).await;
    }
    Ok(records)
}

/// Runs `jobs` on several threads, and waits for the last one.
async fn make(runtime: &rt::Context, jobs: Vec<Job>) {
    let threads = jobs.len().min(runtime.tokens().count()).min(THREADS);
    let jobs = Arc::new(rt::Mutex::new(jobs));
    let (done, mut ended) = rt::channel();
    let done = Arc::new(done);
    for _ in 0..threads {
        let (jobs, done) = (Arc::clone(&jobs), Arc::clone(&done));
        runtime.tokens().detach(move || {
            let run = || {
                loop {
                    let Some(job) = jobs.lock().pop() else { return };
                    job();
                }
            };
            done.send(catch_unwind(AssertUnwindSafe(run)));
        });
    }
    for _ in 0..threads {
        if let Some(Err(panic)) = ended.next().await {
            resume_unwind(panic);
        }
    }
}
