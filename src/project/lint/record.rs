//! Each project and worktree shares the types that rsc reads from a library. A body edit can move a definition
//! without changing a type. Packages in the store keep their definition locations in a separate note.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use rsc_lint::{
    analysis::{self, store, typed},
    clippy::verified::format_macros,
    resolve::{
        Crate, Input,
        expand::{Arena, Expanded, OUT_DIR},
    },
};

#[cfg(feature = "toolchain")]
use super::krate::{self, CrateLint};
use super::{Cx, Edition, Failure, Query, Root, normal, slashed, syntax};
use crate::{
    digest::{B3, B3Stream},
    engine::{Reads, inputs::FileDigest},
    evidence::collected,
    format::{
        cfg::{Class, class, setting},
        state::persist,
    },
    model::{Interner, Sym},
    plan::{Input as Linked, Place, Units},
    project::{CrateKind, cfgs},
    store::Store,
    sys::{
        fs::{TYPE_NOTES, fetched, fetched_at, note_fetched, note_types, type_payload},
        rt,
    },
    toolchain::{Lowering, lower},
};

/// One crate loads a file at most this number of times. rustc refuses a cycle of modules, which would load it forever.
const LOADS: u32 = 64;
/// The most threads that make records. They take no slot of the machine, as those of the native format check.
const THREADS: usize = 6;

/// What the run of a build script found, and the directory of its output below the store.
pub(crate) type Run = (Arc<lower::Found>, String);

/// What rustc compiles as one crate, but its sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Code {
    pub(crate) name: String,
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
    /// `OUT_DIR` of that run, below the store. Two runs with equal output share it.
    out: Option<String>,
    /// Whether `cfg` holds each target feature. A flag can select another processor.
    features: bool,
    /// The fact collector that wrote the record of its standard library. `None` for the record of the rsc of this program.
    standard: Option<B3>,
}

persist!(Code {
    name,
    dir,
    path,
    edition,
    externs,
    cfg,
    custom,
    out,
    features,
    standard
});

/// The libraries that a unit links, by the names that its code uses.
fn links(units: &Units, index: usize) -> impl Iterator<Item = (Sym, usize)> {
    units.units[index].inputs.iter().filter_map(|input| match *input {
        Linked::Link { name, unit } => Some((name, unit.index())),
        _ => None,
    })
}

/// The records that the crates of a plan link. A record of a library names the definitions of the standard library by
/// their number in its record, so each one needs the same record of it.
pub(crate) struct Records {
    /// That of each library, by its unit.
    libraries: BTreeMap<usize, B3>,
    /// The package and build output directories of the records of immutable sources.
    pub(crate) places: Places,
    /// [`Code::standard`].
    standard: Option<B3>,
}

/// The directories of a library by the name that rsc gives its definitions.
#[derive(Default)]
pub(crate) struct Places(BTreeMap<String, Library>);

/// A new source generation replaces the locations even when the type record stays the same.
struct Library {
    dir: PathBuf,
    out: Option<String>,
    note: Option<Box<store::Places>>,
}

impl Places {
    /// The source and byte of a definition. A macro can give a definition without a place.
    pub(crate) async fn find(
        &mut self,
        runtime: &rt::Context,
        store: &Path,
        name: &str,
        row: u32,
    ) -> Option<(PathBuf, usize)> {
        let Library { dir, out, note } = self.0.get_mut(name)?;
        if note.is_none() {
            let (notes, key) = (store.join(TYPE_NOTES), places(name));
            *note = runtime
                .blocking(usize::MAX, move || {
                    store::Places::read(fetched(&notes, &key, usize::MAX)?)
                        .ok()
                        .map(Box::new)
                })
                .await;
        }
        let (path, start) = note.as_ref()?.find(row)?;
        let file = normal(&store.join(source(store, dir, out.as_deref(), path)?));
        file.starts_with(store).then_some((file, start))
    }
}

/// The key of the separate note of definition locations. A record refers to another by its types alone.
fn places(name: &str) -> String {
    format!("places {name}")
}

/// The path below the package base, or the absolute path in the store for a file from a build script.
fn source(store: &Path, dir: &Path, out: Option<&str>, path: &str) -> Option<PathBuf> {
    Some(match path.strip_prefix(OUT_DIR) {
        Some(file) => store.join(normal(Path::new(&format!("{}{file}", out?)))),
        None => normal(&dir.join(path)),
    })
}

impl Code {
    /// What rustc compiles for the unit `index`, which links `records`. `script` gives the result of a run of a build
    /// script. `None` for a unit whose target has no facts.
    pub(crate) fn of(
        names: &Interner,
        (units, lowering): (&Units, &Lowering),
        records: &Records,
        index: usize,
        script: &impl Fn(u32) -> Option<Run>,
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
        let run = lowering.run_of[index].map(|run| {
            let (found, mut out) = script(run)?;
            lowering.out_dir(units, names, run, |below| out.push_str(&below.concat()));
            Some((found, out))
        });
        let set = run.iter().flatten().flat_map(|(found, _)| &found.cfgs);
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
                .map(|(name, library)| (krate(name), records.libraries.get(&library).copied()))
                .collect(),
            cfg,
            custom: !matches!(run, Some(None)) && set.clone().all(|part| part.at.is_none()),
            out: run.flatten().map(|(_, out)| out),
            // rustc adds a feature to a Wasm crate that unwinds.
            features: codegen.rustflags.is_empty() && !facts.has("target_family", Some("wasm")),
            standard: records.standard,
        })
    }

    /// Whether rustc sets this option for the crate. `None` for an option that something else can also set.
    pub(crate) fn holds(&self, name: &str, value: Option<&str>) -> Option<bool> {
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

    /// The path of a file of the crate, whose base is `root`.
    pub(crate) fn file(&self, root: &Path, path: &str) -> PathBuf {
        normal(&root.join(self.place(path)))
    }

    /// The edition for the parser.
    pub(crate) fn syntax(&self) -> rsc_syntax::Edition {
        syntax(self.edition)
    }

    /// The same crate with the code of its tests, which an editor also shows.
    pub(crate) fn tested(mut self) -> Self {
        self.cfg.push(("test".to_owned(), None));
        self
    }

    /// Whether the types of its standard library are those of its own toolchain.
    pub(crate) fn typed(&self) -> bool {
        self.standard.is_some()
    }

    /// What `work` makes of the crate as its files write it, of the code that its macros give, and of `types`, the types
    /// and the macros of the other crates. `load` gives the bytes of a path below the base, or of a file in `store` that
    /// the build script wrote. It gets each path one time.
    pub(crate) fn read<B: AsRef<[u8]> + ?Sized, T>(
        &self,
        store: &Path,
        types: store::Store,
        mut load: impl FnMut(&Path) -> Option<Arc<B>>,
        work: impl FnOnce(&Crate<'_>, &analysis::Source<'_>, store::Store) -> T,
    ) -> T {
        let crates = self.crates();
        let input = Input {
            edition: self.syntax(),
            crates: &crates,
            cfg: &|name, value| self.holds(name, value),
        };
        let (files, mut loads) = (Arena::default(), BTreeMap::new());
        let mut load = |path: &str| {
            // A library of procedural macros gives other crates no more than an empty one.
            if self.path.as_os_str().is_empty() {
                return Some(&[][..]);
            }
            let place = source(store, &self.dir, self.out.as_deref(), path)?;
            let index = loads.len();
            let (count, bytes) = loads.entry(place).or_insert_with_key(|path| {
                let bytes = files.set(index, load(path)).ok().and_then(Option::as_deref);
                (0, bytes.map(AsRef::as_ref))
            });
            *count += 1;
            bytes.filter(|_| *count <= LOADS)
        };
        let root = slashed(&self.path);
        let expanded = Expanded::read("", &root, input, &types, &mut load, || false);
        let code = expanded.as_ref().ok().map(Expanded::facts);
        let facts = match (&expanded, &code) {
            (Ok(expanded), Some(code)) => expanded.written(code),
            // The source alone gives the facts of a crate that is too large for the expansion or names a file two times.
            _ => Crate::read(&root, &input, &mut load),
        };
        work(&facts, &analysis::Source::new(code.as_ref().unwrap_or(&facts)), types)
    }

    /// The types and the macros of the other crates from the records in `store`, and the path of each macro of a direct one
    /// that Clippy reads as a call of `format_args!`, such as `log::info`.
    pub(crate) fn linked(&self, store: &Path) -> (store::Store, Vec<String>) {
        let (mut marked, notes) = (BTreeMap::new(), store.join(TYPE_NOTES));
        let mut read = |name: &str| {
            let mut types = type_payload(&notes, name)?;
            let line = types.as_slice().iter().position(|byte| *byte == b'\n')?;
            if line != 0 {
                let macros = str::from_utf8(&types.as_slice()[..line]).ok()?;
                // A missing separator can expose a newline in the binary record.
                if !macros.split(' ').all(|name| {
                    let mut chars = name.strip_prefix("r#").unwrap_or(name).chars();
                    chars.next().is_some_and(rsc_syntax::is_identifier_start)
                        && chars.all(rsc_syntax::is_identifier_continue)
                }) {
                    return None;
                }
                marked.insert(name.to_owned(), macros.to_owned());
            }
            types.nth(line)?;
            Some(types)
        };
        let mut types = standard(self.standard, store);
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
    fn record<B: AsRef<[u8]>>(&self, store: &Path, load: impl FnMut(&Path) -> Option<Arc<B>>) -> (Payload, Vec<u8>) {
        self.read(store, self.linked(store).0, load, |facts, code, types| {
            let mut record = typed::record(&self.name, code, types).ok();
            let places = record.as_mut().map(|record| std::mem::take(&mut record.places));
            (recorded(facts, record), places.unwrap_or_default())
        })
    }
}

/// The file in `store` with the record of the standard library that the fact collector `key` wrote.
fn written(store: &Path, key: &B3) -> PathBuf {
    Store::new(store.to_owned()).toolchains(&format!("{}/{}", collected::names(key, None), collected::STANDARD))
}

/// The types of the standard library that the collector `key` wrote, else those of rsc. A file that rsc cannot read
/// gives none. Each crate of a plan shares the load for its compiler.
fn standard(key: Option<B3>, store: &Path) -> store::Store {
    type Load = Arc<OnceLock<store::Store>>;
    static LOADS: rt::Mutex<Vec<(B3, Load)>> = rt::Mutex::new(Vec::new());
    let Some(key) = key else { return bundled() };
    // Keep this record and any loads still in progress. An unrelated compiler never waits for file I/O.
    let load = {
        let mut loads = LOADS.lock();
        loads.retain(|(held, load)| *held == key || load.get().is_none());
        match loads.iter().find(|(held, _)| *held == key) {
            Some((_, load)) => Arc::clone(load),
            None => {
                let load = Arc::new(OnceLock::new());
                loads.push((key, Arc::clone(&load)));
                load
            }
        }
    };
    load.get_or_init(|| {
        fs::read(written(store, &key))
            .ok()
            .and_then(|bytes| store::Store::read(&bytes).ok())
            .unwrap_or_default()
    })
    .clone()
}

/// The types of the standard library of the pin of rsc. An editor has those of the toolchain of its project, so no
/// archive holds these.
fn bundled() -> store::Store {
    #[cfg(feature = "toolchain")]
    return store::Store::standard();
    #[cfg(not(feature = "toolchain"))]
    store::Store::default()
}

/// The macro line and the encoded types stay separate until the store writes the note.
pub(super) type Payload = [Vec<u8>; 2];

/// The record of a library: a line with the names of its macros that Clippy reads as calls of `format_args!`, then its
/// types. A type with too many levels leaves the crate without its types.
pub(super) fn recorded(facts: &Crate<'_>, types: Option<store::Record>) -> Payload {
    let macros: BTreeSet<String> = facts
        .files()
        .flat_map(|(_, tree)| format_macros(tree.source()))
        .collect();
    let mut line = macros.into_iter().collect::<Vec<_>>().join(" ").into_bytes();
    line.push(b'\n');
    [line, types.map(|types| types.types).unwrap_or_default()]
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
pub(super) async fn save(cx: &mut Cx<'_>, root: &Path, record: Payload) -> Result<B3, Failure> {
    let mut hash = B3Stream::default();
    for bytes in &record {
        hash.update(bytes);
    }
    let name = hash.digest();
    let (area, key) = (shared(cx, root).join(TYPE_NOTES), key(&name));
    // A sweep of the store can remove the note.
    let note = fetched_at(&area, &key);
    let write = move || note_types(&area, &key, &record);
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
        let (code, store) = (code.clone(), shared(cx, root).to_owned());
        let work = move |load: &mut dyn FnMut(&Path) -> File| code.record(&store, |path| Some(load(path)?.1)).0;
        let record = files(cx, root, work).await?;
        save(cx, root, record).await
    }
}

/// The store that holds the records, for a computation of the project at `root`.
pub(super) fn shared<'s>(cx: &'s Cx<'_>, root: &'s Path) -> &'s Path {
    cx.store().unwrap_or(root)
}

type Job = Box<dyn FnOnce() + Send>;

/// The records that the units `of` link. The store gets each one that it lacks. A library has none when the run of its
/// build script changed its sources.
pub(crate) async fn records(
    cx: &mut impl Reads,
    root: &Root,
    (units, lowering): (&Units, &Lowering),
    store: &Path,
    of: Vec<usize>,
    script: &impl Fn(u32) -> Option<Run>,
) -> Result<Records, Failure> {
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
    let collector = lowering.compilers.first().and_then(|compiler| compiler.collector);
    let mut records = Records {
        libraries: BTreeMap::new(),
        places: Places::default(),
        standard: collector.filter(|key| written(store, key).exists()),
    };
    for level in levels {
        let mut jobs: Vec<Job> = Vec::new();
        for index in level {
            if lowering.run_of[index]
                .and_then(script)
                .is_some_and(|(found, _)| found.private)
            {
                continue;
            }
            let code = Code::of(&cx.names().read(), (units, lowering), &records, index, script);
            let Some(mut code) = code else { continue };
            if macros(index) {
                (code.path, code.externs, code.cfg) = Default::default();
            } else if matches!(units.units[index].place, Place::Member | Place::Path) {
                let dir = Arc::clone(&root.dir);
                #[cfg(feature = "toolchain")]
                if lowering.runs_clippy(index)
                    && let Some(inputs) = krate::inputs(cx, root, (units, lowering), &records, index, script).await?
                {
                    let record = cx.get::<CrateLint>(&(dir, inputs)).await?.record;
                    (records.libraries).extend(record.map(|record| (index, record)));
                    continue;
                }
                let record = *cx.get::<Record>(&(dir, code)).await?;
                records.libraries.insert(index, record);
                continue;
            }
            // The directory of a package in the store names its sources.
            let record = B3::of(format!("{build} {code:?}").as_bytes());
            records.libraries.insert(index, record);
            let name = key(&record);
            let spots = places(&name);
            let library = Library {
                dir: code.dir.clone(),
                out: code.out.clone(),
                note: None,
            };
            if !fetched_at(&notes, &name).exists() || !fetched_at(&notes, &spots).exists() {
                let (notes, base, name) = (notes.clone(), store.to_owned(), name.clone());
                jobs.push(Box::new(move || {
                    let (text, locations) = code.record(&base, |path| fs::read(base.join(path)).ok().map(Arc::new));
                    note_fetched(&notes, &spots, &locations);
                    note_types(&notes, &name, &text);
                }));
            }
            records.places.0.insert(name, library);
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

/// A missing macro separator must not turn binary types into names for the format lint.
#[test]
fn library_note_identity() {
    let dir = crate::scratch::Scratch::new("library-note").unwrap();
    let store = dir.join("store");
    let notes = store.join(TYPE_NOTES);
    let mut code = Code {
        name: "dep".to_owned(),
        dir: PathBuf::new(),
        path: "lib.rs".into(),
        edition: Edition::E2021,
        externs: Vec::new(),
        cfg: Vec::new(),
        custom: false,
        out: None,
        features: false,
        standard: None,
    };
    let ([line, types], _) = code.record(&store, |_| Some(Arc::new(b"pub struct Widget;".to_vec())));
    assert_eq!(line, b"\n");
    for (header, expected) in [
        ("r#type 通知\n".as_bytes(), vec!["dep::r#type", "dep::通知"]),
        (b"missing", vec![]),
        (b"\xff\n", vec![]),
    ] {
        let payload = [header, &types].concat();
        let name = B3::of(&payload);
        note_types(&notes, &key(&name), &[header.to_vec(), types.clone()]);
        code.externs = vec![("dep".to_owned(), Some(name))];
        assert_eq!(code.linked(&store).1, expected);
    }
}
