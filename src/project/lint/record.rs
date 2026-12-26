//! The record of each library that a crate links: the types that other crates can name, as rsc reads them from the source
//! of the library. A record is a note of the store, so each project and each worktree shares it. No record needs a build
//! of its library, and no edit of a function body changes one.

use std::{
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
        expand::{Arena, Expanded},
    },
};

use super::{
    Cx, Edition, Failure, Query, Root,
    krate::{self, CrateLint},
    normal, slashed, syntax,
};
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
    pub(super) name: String,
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
        let krate = |name| lower::crate_name(names.text(name)).into_owned();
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
            name: krate(unit.krate),
            dir: text(unit.dir).into(),
            path: text(unit.path).into(),
            edition: unit.edition,
            externs: links(units, index)
                .map(|(name, library)| (krate(name), records.get(&library).copied()))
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

    /// What `work` makes of the crate as its files write it and of the code that its macros give. `load` gives the bytes
    /// of a path below the base, and it gets each path one time.
    pub(super) fn read<B: AsRef<[u8]> + ?Sized, T>(
        &self,
        mut load: impl FnMut(&Path) -> Option<Arc<B>>,
        work: impl FnOnce(&Crate<'_>, &analysis::Source<'_>) -> T,
    ) -> T {
        let crates = self.crates();
        let input = Input {
            edition: syntax(self.edition),
            crates: &crates,
            cfg: &|name, value| self.holds(name, value),
        };
        let (files, mut loads) = (Arena::default(), BTreeMap::new());
        let mut load = |path: &str| {
            // A library of procedural macros gives other crates no more than an empty one.
            if self.path.as_os_str().is_empty() {
                return Some(&[][..]);
            }
            let index = loads.len();
            let (count, bytes) = loads.entry(self.place(path)).or_insert_with_key(|path| {
                let bytes = files.set(index, load(path)).ok().and_then(Option::as_deref);
                (0, bytes.map(AsRef::as_ref))
            });
            *count += 1;
            bytes.filter(|_| *count <= LOADS)
        };
        let root = slashed(&self.path);
        let expanded = Expanded::read("", &root, input, &mut load, || false);
        let (facts, code) = match &expanded {
            Ok(expanded) => (expanded.written(), Some(expanded.facts())),
            // The source alone gives the facts of a crate that is too large for the expansion or names a file two times.
            Err(_) => (Crate::read(&root, &input, &mut load), None),
        };
        work(&facts, &analysis::Source::new(code.as_ref().unwrap_or(&facts)))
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

    /// The record of the crate, from its sources alone.
    fn record<B: AsRef<[u8]>>(&self, notes: &Path, load: impl FnMut(&Path) -> Option<Arc<B>>) -> Vec<u8> {
        self.read(load, |facts, code| {
            recorded(facts, typed::record(&self.name, code, self.linked(notes).0).ok())
        })
    }
}

/// The record of a library: a line with the names of its macros that Clippy reads as calls of `format_args!`, then its
/// types. A type with too many levels leaves the crate without its types.
pub(super) fn recorded(facts: &Crate<'_>, types: Option<Vec<u8>>) -> Vec<u8> {
    let macros: BTreeSet<String> = facts
        .files()
        .flat_map(|(_, tree)| format_macros(tree.source()))
        .collect();
    let mut record = macros.into_iter().collect::<Vec<_>>().join(" ").into_bytes();
    record.push(b'\n');
    record.extend(types.unwrap_or_default());
    record
}

/// The key of the note of a record, and the name by which another record names it.
fn key(record: &B3) -> String {
    record.hex().digits(64).to_string()
}

/// A file with its digest.
pub(super) type File = Option<(B3, Arc<rt::Bytes>)>;

/// What `work` makes of the files below `base`. It runs on one worker, and the root gives it each file when it asks.
pub(super) async fn files<T: Send + 'static>(
    cx: &mut Cx<'_>,
    base: &Path,
    work: impl FnOnce(&mut dyn FnMut(&Path) -> File) -> T + Send + 'static,
) -> Result<T, Failure> {
    let mut failed = None;
    let work = move |asker: &mut rt::Asker<PathBuf, File>| {
        work(&mut |path| {
            asker.ask(path.to_owned());
            asker.answer().flatten()
        })
    };
    let answer = (cx.runtime())
        .ask(work, async |mut paths, answers| {
            while let Some(path) = paths.next().await {
                match cx.take_hashed(&base.join(path)).await {
                    Ok(file) => _ = answers.send(file),
                    // The worker finds no other file, and nothing reads its answer.
                    Err(failure) => return failed = Some(failure),
                }
            }
        })
        .await;
    failed.map_or(Ok(answer), Err)
}

/// Gives the store a record of a library of the project. The result names the record.
pub(super) async fn save(cx: &mut Cx<'_>, root: &Path, record: Vec<u8>) -> Result<B3, Failure> {
    let (name, area) = (B3::of(&record), notes(cx, root));
    // A sweep of the store can remove the note.
    let note = fetched_at(&area, &key(&name));
    let write = move || note_fetched(&area, &key(&name), &record);
    cx.runtime().blocking(usize::MAX, write).await;
    cx.renew::<FileDigest>(&note).await?;
    Ok(name)
}

/// The record of a library below the root of the project that has no [`CrateLint`], which gives the record of each other
/// one. The digest of a record names it, so an edit that changes no public type changes no crate that links the library.
pub(crate) struct Record;

impl Query for Record {
    const NAME: &'static str = "LibraryRecord";
    type Key = (Arc<Path>, Code);
    type Value = B3;

    async fn compute(cx: &mut Cx<'_>, (root, code): &Self::Key) -> Result<B3, Failure> {
        let (code, area) = (code.clone(), notes(cx, root));
        let work = move |load: &mut dyn FnMut(&Path) -> File| code.record(&area, |path| Some(load(path)?.1));
        let record = files(cx, root, work).await?;
        save(cx, root, record).await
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
                let linted = match lowering.runs_clippy(index) {
                    true => krate::inputs(cx, root, (units, lowering), &records, index, script).await?,
                    false => None,
                };
                let dir = Arc::clone(&root.dir);
                let record = match linted {
                    Some(inputs) => cx.get::<CrateLint>(&(dir, inputs)).await?.record,
                    None => Some(*cx.get::<Record>(&(dir, code)).await?),
                };
                records.extend(record.map(|record| (index, record)));
                continue;
            }
            // The directory of a package in the store names its sources.
            let record = B3::of(format!("{build} {code:?}").as_bytes());
            records.insert(index, record);
            if !fetched_at(&notes, &key(&record)).exists() {
                let (notes, base) = (notes.clone(), store.to_owned());
                jobs.push(Box::new(move || {
                    let text = code.record(&notes, |path| fs::read(base.join(path)).ok().map(Arc::new));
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
