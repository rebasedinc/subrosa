//! Observed execution: subrosa carries the tracer and runs action processes under it. Their records describe what each
//! process does. The observed set of a run is its trace.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use super::{
    Shared,
    action::{Exec, Failed},
    store_error,
};
use crate::sys::{process::Observation, rt};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    engine::inputs::{DENIED, USER_HOME, home},
    format::{
        native,
        trace::{self, Contact, Event},
    },
    model::hash::{FastMap, FastSet},
    plan::Unit,
    store::{self, Look, Observed, Operation, Purity, Recorded, Store},
    sys::fs::{self, At},
    toolchain::{DEVELOPER_DIR, MACOSX, XCRUN, XCRUN_DB, asks_sdk},
};

/// The rule by which Windows compares names, which the tracer follows too.
#[path = "../../tracer/src/case.rs"]
mod case;
/// The programs that ask for each variable by its name, which the tracer knows too.
#[path = "../../tracer/src/names.rs"]
mod names;

/// The tracer library of the host of `sr`, which `build.rs` compiles from `tracer/src/` with the toolchain that builds
/// `sr`. So each toolchain of a project gets the same library, and none compiles it. Empty on a host that the tracer
/// does not support.
pub(super) const LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tracer"));

/// The host whose processes [`LIBRARY`] enters: the target of its compile (`build.rs`).
pub(super) const SERVED: &str = env!("SUBROSA_TRACER_HOST");

/// Whether the tracer runs on this host.
pub(crate) const TRACED: bool = !LIBRARY.is_empty();

/// The directories of the store in which the runs make their files.
pub(super) const RUNS: [&str; 2] = ["out", "tmp"];
/// The one directory of a sysroot that a path can embed ([`prefixes`]).
const RUSTLIB: &str = "lib/rustlib/";

/// The variables that name the temporary directory: each traced run gets that of its operation, which stays out of each
/// observed set.
const TEMPORARY: [&str; 3] = ["TMPDIR", "TEMP", "TMP"];

/// The root `[env]` in the variables of a trace, where the empty name is the whole environment. A program that gives the
/// tracer no name that it reads can list what it gets ([`super::action::Exec::supplied`]).
pub(super) use names::TABLE;

/// The variable of the key of the entropy of a test run (`tracer/src/entropy.rs`). Its value is the entropy of the run,
/// which the seed of a reused pass names, so it stays out of each observed set.
pub(super) const ENTROPY: &str = "SUBROSA_TRACE_ENTROPY";

/// The entropy of a test run: the seed of the run, and the name of its case. Each request of
/// the run for system entropy takes the bytes of the stream of its process under the key of both. So one seed repeats
/// each stream of a run, and two cases with one seed get two streams.
#[derive(Clone, Copy, Debug)]
pub(super) struct Seed<'n> {
    /// The seed: a new one from the entropy of the host for each run, or the one that the user gives.
    pub(super) seed: u64,
    /// The name of the case, which no other case of the operation has, in each run with the seed: such as
    /// `Tested::case`.
    pub(super) case: &'n str,
}

/// Where the tracer of a build is. A build whose plan traces takes it before its first action, so no action waits for
/// it.
#[derive(Debug, Default)]
pub(super) enum Tracing {
    /// No build of the plan has traced.
    #[default]
    Unneeded,
    /// It is ready, or the host has none.
    Ready(Option<Arc<Tracer>>),
    /// The operation has no library for the build, and the build reported why once.
    Failed,
}

/// The tracer of a build: its library in the store, what each trace leaves out, and where it must enter each program.
#[derive(Debug)]
pub(super) struct Tracer {
    library: PathBuf,
    /// The prefixes of the paths that each trace leaves out, one on each line, as `SUBROSA_TRACE_SKIP`.
    prefixes: String,
    /// Those of the directories of the store in which the runs make their files. A link there can lead to an input.
    runs: String,
    /// The names that a path can hold inside it and still stay out: each line of `prefixes` that names the store, and
    /// the `lib/rustlib/` of each line that names the sysroot.
    embedded: Vec<String>,
    /// The developer directory of Xcode on macOS. The tracer enters each tool there, also one that a launcher in
    /// `/usr/bin` starts. A tool with library validation, such as `git`, refuses it, and its missing record is a gap.
    entered: Option<PathBuf>,
    /// Whether the run of a build script that asks the `xcrun` of the host about the SDK of macOS keys the answer
    /// ([`Look::Sdk`]): the host has the tools of Xcode, and the run gets the `DEVELOPER_DIR` that selects them. An
    /// entry of the root `[env]` can give the run another one, whose SDK no key holds.
    sdk: bool,
    /// The directories of the `PATH` that each action gets, as [`dir_key`] spells them.
    path: FastSet<Vec<u8>>,
    /// The final file of each program that a test of the build runs (`CARGO_BIN_EXE_<name>`).
    programs: FastSet<PathBuf>,
    /// The byte admission of the runtime, which each read of a record takes from.
    budget: rt::Budget,
}

impl Tracer {
    pub(super) fn library(&self) -> &Path {
        &self.library
    }

    /// The lines of the store and of the sysroots, and the other prefixes. The trace of a compiler that a build script
    /// starts leaves out only the others (`programs.rs`).
    pub(super) fn parts(&self) -> (&str, &str) {
        let own = |line: &String| line.strip_suffix(RUSTLIB).unwrap_or(line).len() + 1;
        self.prefixes.split_at(self.embedded.iter().map(own).sum())
    }

    /// The tracer of a compiler that a build script starts, with the library and the prefixes `outside` of the tracer of
    /// the script. The records at `prefix`, and the other files beside them, are no input.
    pub(super) fn nested(library: &Path, outside: &str, prefix: &Path) -> Self {
        Self {
            library: library.to_owned(),
            prefixes: outside.to_owned(),
            runs: prefix.parent().map(sources).unwrap_or_default().join("\n"),
            embedded: Vec::new(),
            entered: None,
            sdk: false,
            path: FastSet::default(),
            programs: FastSet::default(),
            budget: rt::Budget::records(),
        }
    }

    /// Configure the observer separately from the program's environment. The observer records writes under the private
    /// copy `source` of the package. It leaves out the doc directory `docs` of a local step, and the private temporary
    /// directory of a `test`. The directories of the run come first, then an empty line: a path that a link there leads
    /// out of each prefix is in the trace. A `test` also names its checkout ([`Asked::place`]).
    pub(super) fn observation(
        &self,
        prefix: &Path,
        (source, docs, test): (Option<&Path>, Option<&Path>, Option<(&Path, &Path)>),
        seed: Option<Seed<'_>>,
    ) -> Observation {
        let lines = |dir: Option<&Path>| dir.map(sources).unwrap_or_default();
        let own = [
            lines(test.map(|(temporary, _)| temporary)),
            vec![self.runs.clone(), String::new()],
        ]
        .concat();
        let skipped = [own, vec![self.prefixes.clone()], lines(docs)].concat().join("\n");
        let mut observation = Observation::new(&self.library, prefix, skipped.into());
        let env = &mut observation.settings;
        if let Some(source) = source {
            env.push(("SUBROSA_TRACE_SOURCE".into(), sources(source).join("\n").into()));
        }
        // On Windows each record of an image has the mark ([`trace::UNSEEN_PLACE`]).
        #[cfg(unix)]
        if let Some((_, checkout)) = test {
            env.push(("SUBROSA_TRACE_CHECKOUT".into(), sources(checkout).join("\n").into()));
        }
        if let Some(Seed { seed, case }) = seed {
            let key = B3::record(Domain::Entropy, &[&seed.to_le_bytes(), case.as_bytes()].concat());
            env.push((ENTROPY.into(), key.hex().digits(64).into()));
        }
        // The tracer starts subrosa in place of a program that it cannot enter: to supervise it on Linux, and to start a
        // developer tool without its launcher on macOS. Another program that uses this library has no such subrosa.
        #[cfg(unix)]
        if let Some(sr) = crate::sys::process::program() {
            env.push((crate::sys::process::SUPERVISOR.into(), sr.as_os_str().to_owned()));
            #[cfg(target_os = "linux")]
            {
                use crate::sys::process::supervise;
                env.push((supervise::CONFINED.into(), supervise::confined().into()));
            }
        }
        // No process enters subrosa: each process of subrosa that a traced process starts loads the tracer itself.
        // The tracer compares this name, in the spelling of a record, with the program of each process that it starts.
        // It is the program of `$CARGO` and of the MSVC linker (`Symbol::Cargo`). Another program that uses this
        // library, such as a test harness, loads no tracer itself, so it gets none.
        #[cfg(windows)]
        if let (Some(_), Ok(sr)) = (crate::sys::process::program(), std::env::current_exe())
            && let Some(sr) = sr.to_str()
        {
            let sr = sr.replace('\\', "/");
            env.push((
                "SUBROSA_TRACE_OWN".into(),
                sr.strip_prefix("//?/").unwrap_or(&sr).into(),
            ));
        }
        observation
    }

    /// Whether a trace excludes `path`: a `SUBROSA_TRACE_SKIP` prefix matches it or names it, or the path embeds a name of
    /// `embedded` or of `private`, the prefixes of the private temporary directory of a test.
    /// ld64 looks below its SDK for the order file of each output, and for each absolute `-L` directory. rustc gives the
    /// linker the `lib/rustlib/<target>/lib` of the sysroot when a native library, such as `libLLVM.dylib` of
    /// `llvm-tools`, is there. Such a name changes with the output directory or with the place of the toolchain, which
    /// the identity of the toolchain keys, so it is no input.
    fn skips(&self, path: &Path, private: &[String]) -> bool {
        let path = fs::slashed_bytes(path);
        // The directory of a prefix is out too: a listing of `/proc` gives the processes of the host, and one of the
        // store or the private directory of the machine admission gives their entries of the moment. A prefix of files
        // has no `/` at its end, and each file that comes or goes changes its directory.
        (self.prefixes.lines()).any(|prefix| {
            let dir = prefix.rsplit_once('/').map_or(prefix, |(dir, _)| dir);
            after(&path, prefix.as_bytes()).is_some() || matches!(after(&path, dir.as_bytes()), Some(b"" | b"/"))
        }) || (self.embedded.iter().chain(private))
            .any(|name| (0..path.len()).any(|at| after(&path[at..], name.as_bytes()).is_some()))
    }

    /// Whether `path` is a directory on the way to a prefix that the trace leaves out, or that prefix. The prefixes are
    /// those of the tracer and `skipped`, those of the doc directory of a local step of `sr doc`. The store and the
    /// sysroot exist while subrosa runs, and the doc directory exists before a local step starts. So the kind of each
    /// such directory keys nothing. A linker that creates its output examines each of them, and rustdoc examines its
    /// output directory.
    fn leads_to_skipped(&self, path: &Path, skipped: &[String]) -> bool {
        let path = fs::slashed_bytes(path);
        let path = path.strip_suffix(b"/").unwrap_or(&path);
        // The directory of a prefix of files can come and go.
        (self.prefixes.lines().chain(skipped.iter().map(String::as_str)))
            .filter(|prefix| prefix.ends_with('/'))
            .any(|prefix| after(prefix.as_bytes(), path).is_some_and(|rest| rest.starts_with(b"/")))
    }

    /// The program that a process searched `PATH` for when it examined `path`: its file name, when its directory is one
    /// of `PATH`. A search of a shell, and each search on Windows, examines each directory of `PATH` in turn.
    fn searched(&self, path: &Path) -> Option<OsString> {
        let name = path.file_name()?;
        self.path.contains(&dir_key(path.parent()?)).then(|| name.to_owned())
    }
}

/// The bytes of the directory `dir` with no `/` at its end, so that two spellings of one directory of `PATH` are equal.
/// On Windows, each character takes its uppercase ([`case`]).
fn dir_key(dir: &Path) -> Vec<u8> {
    let bytes = fs::slashed_bytes(dir);
    let key = bytes.strip_suffix(b"/").unwrap_or(&bytes);
    match cfg!(windows) {
        true => String::from_utf8_lossy(key)
            .chars()
            .map(case::upper)
            .collect::<String>()
            .into_bytes(),
        false => key.to_vec(),
    }
}

/// The traced name `path` after the prefix `prefix`, or `None` when it does not start with it. Windows compares names
/// by the rule of [`case`], and Unix compares each byte.
fn after<'p>(path: &'p [u8], prefix: &[u8]) -> Option<&'p [u8]> {
    match cfg!(windows) {
        true => case::strip_prefix(path, prefix),
        false => path.strip_prefix(prefix),
    }
}

impl Exec<'_> {
    /// The tracer of the runs of the build (see [`tracer`]).
    pub(super) async fn take_tracer(&self, runtime: &rt::Context) -> Result<Tracer, Failed> {
        let entered = self.xcode.as_ref().map(|xcode| xcode.developer.clone());
        let sysroots = (self.compilers.iter()).flat_map(|compiler| [compiler.sysroot.clone(), compiler.base.clone()]);
        let toolchain = (sysroots.collect(), self.compilers[0].host.clone());
        let mut tracer = tracer(runtime, Arc::clone(&self.shared), toolchain, (entered, &self.host)).await?;
        tracer.sdk = self.xcode.is_some() && self.given(DEVELOPER_DIR).is_none();
        // A nested Cargo opens the locks of its home and its record of the last uses to read and to write. They decide
        // when it runs and what `cargo clean` removes, never what it builds.
        let given = |name| self.given(name).flatten();
        if let Some(home) = home((given("CARGO_HOME"), given(USER_HOME)), ".cargo") {
            let files = |dir: String| format!("\n{dir}.package-cache\n{dir}.global-cache");
            tracer.prefixes.extend(sources(&home).into_iter().map(files));
        }
        let (names, programs) = (self.names.read(), self.units.units.iter().flat_map(Unit::exes));
        tracer.programs = programs.map(|bin| self.exe(&names, bin)).collect();
        Ok(tracer)
    }
}

/// The tracer of a run in the store operation `shared`: its library in the store ([`library`]), what each trace leaves
/// out, the developer directory of Xcode that it must enter, and the directories of the `PATH` of `host`. It owns what
/// it needs.
///
/// # Errors
///
/// SR5014 when the library does not serve `toolchain_host`, and SR5002 when the store fails.
pub(super) fn tracer<'r>(
    runtime: &'r rt::Context,
    shared: Arc<Shared>,
    (sysroots, toolchain_host): (Vec<PathBuf>, String),
    (entered, host): (Option<PathBuf>, &[(OsString, OsString)]),
) -> impl Future<Output = Result<Tracer, Failed>> + use<'r> {
    let path = (host.iter().find(|(name, _)| name.to_str().is_some_and(is_path)))
        .map(|(_, value)| std::env::split_paths(value).map(|dir| dir_key(&normal(&dir))).collect())
        .unwrap_or_default();
    async move {
        let library = library(runtime, &shared, &toolchain_host).await?;
        let store = shared.store.path("");
        let (prefixes, runs, embedded) = runtime.blocking(0, move || prefixes(&store, &sysroots)).await;
        Ok(Tracer {
            library,
            prefixes,
            runs,
            embedded,
            entered,
            sdk: false,
            path,
            programs: FastSet::default(),
            budget: runtime.buffers().clone(),
        })
    }
}

/// [`LIBRARY`] for the C library of this host. The tracer hooks a function that glibc has from version 2.29. std starts a
/// program in another directory with it, or with a fork when no library of the process names it. So for an older glibc,
/// the library does not name it.
fn served() -> Cow<'static, [u8]> {
    #[cfg(target_os = "linux")]
    {
        const NAME: &[u8] = b"posix_spawn_file_actions_addchdir_np\0";
        /// The first bytes of a glibc, which hold the names of its functions.
        const NAMES: u64 = 1 << 18;
        let find = |bytes: &[u8]| bytes.windows(NAME.len()).position(|name| name == NAME);
        let names = std::fs::canonicalize(crate::sys::process::LOADER).and_then(|loader| {
            let mut names = Vec::new();
            let library = std::fs::File::open(loader.with_file_name("libc.so.6"))?;
            library.take(NAMES).read_to_end(&mut names)?;
            Ok(names)
        });
        if let Some(at) = find(LIBRARY).filter(|_| !names.is_ok_and(|names| find(&names).is_some())) {
            let mut library = LIBRARY.to_vec();
            library[at] = b'-';
            return library.into();
        }
    }
    LIBRARY.into()
}

/// Selects a Linux tracer by architecture and ABI. Distributions can supply their own vendor name.
fn tracer_bytes(host: &str) -> Option<Cow<'static, [u8]>> {
    if host == SERVED {
        return Some(served());
    }
    #[cfg(all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    if let Some((arch, rest)) = host.split_once('-')
        && arch == std::env::consts::ARCH
        && let Some((_, abi)) = rest.split_once('-')
    {
        return match abi {
            "linux-gnu" => Some(served()),
            "linux-musl" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/tracer-musl")).into()),
            _ => None,
        };
    }
    None
}

/// The tracer library in the store of `shared`, for a toolchain of the host `toolchain_host`. The store gives the
/// library that an earlier operation wrote. Else the operation of the command writes [`LIBRARY`] now, as an action
/// whose key is the digest of its bytes. So each toolchain and each operation of a store share one library.
///
/// # Errors
///
/// SR5014 when the library does not serve `toolchain_host`, and SR5002 when the store fails.
async fn library(runtime: &rt::Context, shared: &Arc<Shared>, toolchain_host: &str) -> Result<PathBuf, Failed> {
    let host = toolchain_host.to_owned();
    let bytes =
        (runtime.blocking(0, move || tracer_bytes(&host)).await).ok_or_else(|| vec![unserved(toolchain_host)])?;
    let (store, library) = (&shared.store, file());
    let mut e = Encoder::new(Domain::Invocation);
    e.str("tracer");
    e.digest(&B3::of(&bytes));
    let invocation = e.finish();
    let key = store::key(&invocation, &Observed::default().digest());
    let claims = rt::Claims::new(1);
    let claimed = store.clone();
    let claim = claims
        .take(runtime, move || claimed.open_claim(&invocation), std::future::pending())
        .expect("one tracer write has claim capacity")
        .await
        .map_err(|error| vec![store_error(&error)])?;
    let (found, name) = (store.clone(), library.clone());
    let kept = runtime.blocking(0, move || {
        let recorded = found.result(&key)?;
        recorded.artifacts.iter().find(|(artifact, _)| *artifact == name)?;
        let path = found.path(&recorded.dir).join(&name);
        if path.is_file() {
            return Some(path);
        }
        // A record whose library is gone goes, because the record of a key that exists wins.
        found.forget(&key);
        None
    });
    if let Some(path) = kept.await {
        return Ok(path);
    }
    let begun = Arc::clone(shared);
    let begun = runtime.blocking(0, move || begun.operation()).await;
    let operation = begun.map_err(|error| vec![store_error(&error)])?;
    let mut written = Vec::new();
    let wrote = write(runtime, store, &operation, (invocation, key), &mut written, bytes).await;
    // The claim kept each peer of the invocation out until the record.
    drop(claim);
    // Its records are durable at the end of the operation, whose flush covers them.
    (shared.written.lock()).append(&mut written);
    wrote.map(|dir| store.path(&dir).join(library))
}

/// The trace of a probe of this subrosa under the tracer of an outer run ([`probing`]): its tracer, its records, and the
/// new directory that holds them and the library.
pub(crate) struct Probing {
    tracer: Tracer,
    prefix: PathBuf,
    dir: PathBuf,
    /// The time before the probe, by the clock that stamps a change of a file.
    started: i64,
}

/// Under the tracer of an outer run, the trace of a probe (`inputs::probe`): the probe runs under a trace of its own,
/// with the library of this subrosa in a new directory below the temporary directory, so that tracer does not enter it,
/// and this subrosa gives that tracer what the probe did ([`Probing::give`]). `None` with no outer tracer, or when the
/// directory or the library cannot be written: the probe then runs in the run of that tracer, as before.
pub(crate) fn probing(budget: &rt::Budget) -> Option<Probing> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !TRACED || !crate::sys::tracer::traced() {
        return None;
    }
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sr-probe-{}-{number}", fs::operation_id()));
    std::fs::create_dir(&dir).ok()?;
    let library = dir.join(file());
    if std::fs::write(&library, served()).is_err() {
        // A directory that takes no library holds nothing of the probe.
        drop(std::fs::remove_dir_all(&dir));
        return None;
    }
    let (prefixes, runs, embedded) = prefixes(&dir, &[]);
    let tracer = Tracer {
        library,
        prefixes,
        runs,
        embedded,
        entered: None,
        sdk: false,
        path: FastSet::default(),
        programs: FastSet::default(),
        budget: budget.clone(),
    };
    Some(Probing {
        tracer,
        prefix: dir.join("probe-"),
        dir,
        started: fs::changes_from(),
    })
}

impl Probing {
    /// Configure the probe to record its own inputs.
    pub(crate) fn configure(&self, spec: &mut crate::sys::process::ProcessSpec) {
        spec.env.extend(temporaries(&self.dir));
        spec.observation = Some(self.tracer.observation(&self.prefix, (None, None, None), None));
    }

    /// Reads the records of the probe, which gives the tracer of the outer run what it did ([`delegate`]), with no
    /// clock and no entropy: subrosa keys a probe by its program. Then removes its directory.
    pub(crate) fn give(self) {
        read(
            &self.tracer,
            &self.prefix,
            (&self.dir, None),
            &[],
            (None, None, None),
            (self.started, Scope::Action((&[], &self.dir, None))),
        );
        // A directory that stays is below the temporary directory, which its owner removes.
        drop(std::fs::remove_dir_all(&self.dir));
    }
}

/// The file name of the library of the tracer on this host.
fn file() -> String {
    format!(
        "{}sr_tracer{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

/// SR5014: the library does not serve the host `toolchain_host` of the toolchain.
fn unserved(toolchain_host: &str) -> Diagnostic {
    let hosts = SERVED.strip_suffix("-gnu").map_or_else(
        || format!("`{SERVED}`"),
        |linux| format!("`{SERVED}` or `{linux}-musl`"),
    );
    let note = format!("the toolchain runs on `{toolchain_host}`. This release supports {hosts}");
    Diagnostic::error(
        "SR5014",
        "the tracer of subrosa does not serve the host of the toolchain",
    )
    .note(note)
    .help(format!("select a toolchain for {hosts}"))
}

/// Writes [`LIBRARY`] into the store `store` in `operation`, as the result of the key `key` of `invocation`. Gives the
/// output directory of the record that the key has. Each record that it writes goes into `written`.
async fn write(
    runtime: &rt::Context,
    store: &Store,
    operation: &Arc<Operation>,
    (invocation, key): (B3, B3),
    written: &mut Vec<PathBuf>,
    bytes: Cow<'static, [u8]>,
) -> Result<String, Failed> {
    let library = file();
    let started = Instant::now();
    // The file starts in the private directory of the operation, so an interrupt leaves no output directory.
    let private = operation.file("tracer");
    let (shared, tokens, operation) = (store.clone(), runtime.tokens().clone(), Arc::clone(operation));
    let (budget, len) = (runtime.buffers().clone(), bytes.len());
    let publish = move || {
        let store = shared;
        std::fs::write(&private, bytes).at(&private)?;
        let dir = store.create_out(&key, false)?;
        let path = store.path(&dir).join(library);
        std::fs::rename(&private, &path).at(&path)?;
        let sealed = operation.seal(&store, &dir, (&tokens, &budget), (None, None), (false, None))?;
        let recorded = Recorded {
            dir,
            tree: sealed.tree,
            artifacts: sealed.files,
            shared: Vec::new(),
            consumed: Vec::new(),
            runs: Vec::new(),
            observed: Observed::default(),
            diagnostics: Vec::new(),
            found: None,
            duration: crate::sys::rt::elapsed(started),
            front: 0,
            purity: Purity::Tracked,
            operation: operation.id().to_owned(),
        };
        let (winner, record) = operation.record(&store, (&key, &invocation), recorded)?;
        let mut written = sealed.written;
        written.push(record);
        Ok::<_, io::Error>((winner, written))
    };
    let published = runtime.blocking(len, publish).await;
    let (winner, records) = published.map_err(|error| vec![store_error(&error)])?;
    written.extend(records);
    Ok(winner.dir)
}

/// The prefixes that each trace leaves out: the store, the private directory, the temporary directory of each run, the
/// keyed sysroots, the kernel filesystems of Unix, the private directory of the machine admission, and the images of the
/// .NET Framework, each also by its real path. Gives the lines, then those of the directories in which the runs make
/// their files, and the names that a path can embed and stay out ([`Tracer::skips`]): those of the store, and the
/// `lib/rustlib/` of the sysroot. A sysroot such as `/usr` is too short a name to embed, so only its `lib/rustlib/` is
/// one.
fn prefixes(store: &Path, sysroots: &[PathBuf]) -> (String, String, Vec<String>) {
    let runs: Vec<String> = (sources(store).iter())
        .flat_map(|line| RUNS.map(|dir| format!("{line}{dir}/")))
        .collect();
    let mut lines = Vec::new();
    spelled(store, &mut lines);
    let stores = lines.len();
    for sysroot in sysroots {
        spelled(sysroot, &mut lines);
        // dyld can name a compiler under /private through the corresponding link, such as /tmp.
        #[cfg(target_os = "macos")]
        if let Ok(tail) = sysroot.strip_prefix("/private") {
            let alias = Path::new("/").join(tail);
            if fs::real(&alias).as_deref().is_ok_and(|real| real == sysroot) {
                spelled(&alias, &mut lines);
            }
        }
    }
    let embedded = (lines[..stores].iter().cloned())
        .chain(lines[stores..].iter().map(|line| format!("{line}{RUSTLIB}")))
        .collect();
    if cfg!(unix) {
        for path in ["/dev", "/proc", "/sys"] {
            spelled(Path::new(path), &mut lines);
        }
    }
    // The machine admission of subrosa decides when an action starts, never what it gives: its private directory,
    // with its sockets, its locks, and its ledger, is no input. The prefix is the root of the namespace of each boot, so
    // a listing of the namespace stays out too. A namespace that does not open names no prefix.
    let admission = (crate::sys::rt::process_namespace().ok())
        .map(|dir| dir.parent().map_or_else(|| dir.clone(), Path::to_path_buf));
    if let Some(root) = &admission {
        spelled(root, &mut lines);
    }
    #[cfg(windows)]
    for path in (std::iter::once(store).chain(sysroots.iter().map(PathBuf::as_path))).chain(admission.as_deref()) {
        native(path, &mut lines);
    }
    // The .NET Framework keeps a precompiled image of each assembly there, and NGen replaces an image at any time. An
    // image holds nothing that its assembly does not give, and .NET looks up that assembly, so the trace holds it.
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        let images = sources(&Path::new(&root).join("assembly"));
        lines.extend(images.into_iter().map(|dir| format!("{dir}NativeImages_")));
    }
    (lines.join("\n"), runs.join("\n"), embedded)
}

/// The lines of `SUBROSA_TRACE_SOURCE` for the private copy `dir` of a package, or of `SUBROSA_TRACE_SKIP` for another
/// directory: each prefix that names it in a record of the tracer.
fn sources(dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    spelled(dir, &mut lines);
    #[cfg(windows)]
    native(dir, &mut lines);
    lines
}

/// The value of `SUBROSA_TRACE_KEEP`: the prefixes of the directories `keeps`, an empty line, and the prefixes of the
/// directories `writes` ([`ProcessSpec::keeps`](crate::sys::process::ProcessSpec::keeps)). The tracer compares the real
/// path of each write with them.
#[cfg(windows)]
pub(super) fn rule(keeps: &[PathBuf], writes: &[PathBuf]) -> OsString {
    let [keeps, writes] = [keeps, writes].map(|dirs| {
        let mut lines = Vec::new();
        for dir in dirs {
            spelled(dir, &mut lines);
        }
        lines.join("\n")
    });
    format!("{keeps}\n\n{writes}").into()
}

/// Adds the prefix of each path below the directory `path` to `lines`, once. The prefix is the directory as subrosa
/// names it, then its real path. Each has `/` for each separator and a `/` at its end.
fn spelled(path: &Path, lines: &mut Vec<String>) {
    let real = crate::sys::fs::real(path).ok();
    for path in std::iter::once(path).chain(real.as_deref()) {
        let path = path.display().to_string();
        // A record names a share as `//host/share`, also for its real path `\\?\UNC\host\share`.
        #[cfg(windows)]
        let path = path.replace(r"\\?\UNC\", r"\\").replace('\\', "/");
        let line = format!("{}/", path.trim_end_matches('/'));
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
}

/// Adds the prefix of the directory `path` with the NT name of its volume, and the prefix of its 8.3 short name, to
/// `lines`. A tool can name a file so: the feature probes of aws-lc-sys under `cl.exe` name each object below the
/// output directory of the run by its short name. A field of the tracer holds at most 4095 bytes, and a native prefix
/// is optional, so a prefix that does not fit stays out.
#[cfg(windows)]
fn native(path: &Path, lines: &mut Vec<String>) {
    let real = crate::sys::fs::real(path).ok();
    let short = real.as_deref().and_then(|real| crate::sys::fs::short_path(real).ok());
    for path in (crate::sys::fs::device_path(path).ok().into_iter()).chain(short) {
        let path = path.to_string_lossy().replace('\\', "/");
        let line = format!("{}/", path.trim_end_matches('/'));
        let size = lines.iter().map(|line| line.len() + 1).sum::<usize>() + line.len();
        if size < 4096 && !lines.contains(&line) {
            lines.push(line);
        }
    }
}

/// Run activity from process records: observed paths with observation kinds, read variables, and
/// purity.
#[derive(Debug)]
pub(super) struct Trace {
    /// Process ID from the root trace header.
    pub(super) process: Option<u32>,
    /// Each path, relative to the root with `/` or absolute, and how a process observed it, sorted.
    pub(super) paths: Vec<(OsString, Look)>,
    /// Each path outside the store and the sysroot that a process wrote, created, renamed, or removed, relative to the
    /// root with `/` or absolute.
    pub(super) written: Vec<OsString>,
    /// Each path whose write the host refused, as the process named it, at most [`REFUSED`].
    pub(super) refused: Vec<PathBuf>,
    /// Each input that a process linked, which is a name of `paths`.
    pub(super) linked: Vec<OsString>,
    /// Each variable that a process read.
    pub(super) variables: FastSet<String>,
    /// Each one that the code of the build asked for ([`asks`]), with whether only code that the process loaded after its
    /// start did, as a proc macro is.
    pub(super) asked_by_code: FastMap<String, bool>,
    pub(super) purity: Purity,
    /// Whether a process wrote below the private copy of the package of the run.
    pub(super) source: bool,
    /// Whether an image of the run read the realtime clock, and whether one requested system entropy.
    pub(super) clock: bool,
    pub(super) entropy: bool,
    /// Effects that prevent reuse. Keep their identities separate from diagnostic text and addresses.
    pub(super) missing_child: bool,
    /// Whether a socket is the one reason that binds the result to its workspace.
    pub(super) external_socket: bool,
    /// What the images of the run asked of where they run.
    pub(super) asked: Asked,
    /// Each path of `paths` whose kind a process examined, by what it found ([`Found`]).
    found: [FastSet<OsString>; 3],
    /// A changed native input. Two conflicting replies take precedence over a later sample.
    moved: Option<(OsString, fs::Change)>,
    /// Whether a writer of the run changed an entry of a directory with no sample of the directory.
    unsampled: bool,
    /// Whether the trace misses a program or an event of the run, so it can miss a write.
    pub(super) hidden: bool,
    /// The state that each lookup keys for a later build.
    metadata: BTreeMap<trace::Call, FastMap<OsString, B3>>,
    /// What the open of each read and of each listing gave ([`Opens`]).
    pub(super) opens: Opens,
    /// What the key of a build script holds in the place of the records of programs of macOS ([`Seen::no_record`]).
    pub(super) system: BTreeSet<(&'static str, Look)>,
    /// The arguments of each Cargo command that a process of the run of a build script started.
    pub(super) cargo: Vec<Vec<String>>,
}

/// The identity of each file that a run opened to read, and of each directory that it listed, by its path ([`path`]):
/// the file, its size, and its change time at the open, and the time of the earliest open. A path is here only when each
/// open of it by the run gave the same file, size, and change time. So a new stat with these three, whose change time
/// comes before the open, shows no change after the run opened it ([`crate::engine::Cx::changed`]).
pub(super) type Opens = FastMap<PathBuf, trace::Held>;

/// What two opens of one path show of its file together: the identity of both with the earlier open time when they
/// agree, and none when an open has none or the two differ.
fn agreed(one: Option<trace::Held>, other: Option<trace::Held>) -> Option<trace::Held> {
    let (one, other) = (one?, other?);
    ((one.index, one.size, one.changed) == (other.index, other.size, other.changed)).then_some(trace::Held {
        at: one.at.min(other.at),
        ..one
    })
}

/// What the images of a run asked of where they run. A process can take the path of its worktree from its working
/// directory, from the resolved path of a name or of a descriptor, or from its whole environment, with no read of a
/// file ([`trace::ENVIRON`], [`trace::LOADED`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Asked {
    /// An image read its whole environment. Always on Linux, whose C library gives it in a variable that no hook sees.
    pub(super) environ: bool,
    /// Code that an image loaded after its start, as a proc macro of rustc, asked where it runs, or read its whole
    /// environment, or can read it with no call that the tracer sees.
    pub(super) loaded: bool,
    /// Such code read a variable by its name. A compile keys its value, and binds for a name whose value is a path of the
    /// worktree, which no key holds ([`super::Exec::binds`]). A test keys only the value in its own environment, and a
    /// program that it starts can give such code another one.
    pub(super) named: bool,
    /// An image of a test learned where its checkout is ([`trace::PLACE`]), so its pass serves that checkout alone.
    /// rustdoc and what it starts to compile a doctest use that place and give no result that depends on it. Of these
    /// images, only code that they loaded counts, such as a proc macro.
    pub(super) place: bool,
}

impl Asked {
    /// What the image of `record` asked. A `linker` of the host loads a plugin of its compiler, and no code of the
    /// project. An image is `own` when it is code of a test, or when such code started it.
    fn of(record: &trace::Record<'_>, linker: bool, own: bool) -> Self {
        let loaded = record.loaded && !linker;
        Self {
            environ: record.environ,
            loaded,
            named: false,
            place: if own { record.place } else { loaded },
        }
    }

    fn and(self, other: Self) -> Self {
        Self {
            environ: self.environ || other.environ,
            loaded: self.loaded || other.loaded,
            named: self.named || other.named,
            place: self.place || other.place,
        }
    }

    /// The flags of a record that asked so. A nested subrosa marks its own place at its start (`sr_own` of the tracer).
    fn flags(self) -> u32 {
        (u32::from(self.environ) * trace::ENVIRON) | (u32::from(self.loaded || self.named) * trace::LOADED)
    }
}

/// What a lookup of a path found: the classes that the stat of subrosa gives again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Entry,
    Absent,
    Denied,
}

impl Found {
    /// What the reply `value` to a metadata lookup found at its path. Fields show an entry. A failure holds the native
    /// error, which takes the class that the stat of subrosa gives it again. `None` for a status of Windows with no
    /// class, which is transient.
    fn of(value: &[u8]) -> Option<Self> {
        let Ok(error) = <[u8; 4]>::try_from(value) else {
            return Some(Self::Entry);
        };
        let error = i32::from_le_bytes(error);
        #[cfg(windows)]
        let tag = trace::metadata::nt::looked(error);
        #[cfg(not(windows))]
        let tag = match io::Error::from_raw_os_error(error) {
            error if crate::engine::inputs::nameless(&error) => b'A',
            error if crate::engine::inputs::denied(&error) => b'D',
            _ => b'S',
        };
        Some(match tag {
            b'S' => Self::Entry,
            b'A' => Self::Absent,
            b'D' => Self::Denied,
            _ => return None,
        })
    }
}

impl Trace {
    /// An input for which the process received conflicting replies during this action.
    pub(super) fn conflicting(&self) -> Option<&OsStr> {
        match &self.moved {
            Some((name, fs::Change::Conflicting)) => Some(name),
            _ => None,
        }
    }

    /// The native reply for this file and lookup, validated after the process returned.
    pub(super) fn metadata(&self, name: &OsStr, call: trace::Call) -> Option<B3> {
        self.metadata.get(&call)?.get(name).copied()
    }

    /// The first examined path in `paths` whose class differs now from the observation ([`Found`]). It changes during
    /// execution. A stat after the run cannot show that change. A reply within an entry gives the entry ([`entry`]).
    pub(super) fn drifted<'p>(&'p self, paths: &'p [(OsString, Look, Option<B3>)]) -> Option<&'p OsStr> {
        if let Some((name, _)) = &self.moved {
            return Some(name);
        }
        let denied = B3::of(&DENIED.to_le_bytes());
        // A process got another answer than the stat gives now: it did not find a path that exists now, or it found
        // one that does not, or the host let it reach a path that it refuses now, or the reverse.
        let changed = |(name, look, digest): &&(OsString, Look, Option<B3>)| {
            if let Look::Metadata(call) = look {
                return self.metadata(name, *call) != *digest || digest.is_none();
            }
            if *look == Look::Served {
                return digest.is_none();
            }
            let now = match digest {
                None => Found::Absent,
                Some(digest) if *digest == denied => Found::Denied,
                Some(_) => Found::Entry,
            };
            *look == Look::Kind
                && [Found::Entry, Found::Absent, Found::Denied]
                    .into_iter()
                    .any(|found| found != now && self.found[found as usize].contains(name))
        };
        paths.iter().find(changed).map(|(name, look, _)| match look {
            Look::Metadata(call) if call.within() => entry(name),
            _ => name.as_os_str(),
        })
    }
}

/// A test delegates its clock and entropy. A draft also checks captured replies against its unchanged inputs.
pub(super) enum Scope<'a> {
    /// A build script, with the prefix of the records of each other build script of the workspace, and the real directory
    /// of its package. An entry that such a script writes moves the times of its directory at each moment, so they show
    /// no second writer of the project. A generator also names the output tree where its children build.
    Action((&'a [PathBuf], &'a Path, Option<&'a Path>)),
    /// A compile, or a check of rustfmt. Its compiler states each input in dep-info, and the trace adds the bytes, the
    /// kinds, and the listings that the tools of the toolchain read. So a native metadata reply that the tools received
    /// keys only the kind of its path, as for a compile with no trace. A proc macro gets each field of a reply, so a
    /// reply that code which the compiler loaded received ([`trace::LATER`]) keys as for an action. A reply of the root
    /// or of a directory above it keeps only the kind: its fields tell where the worktree is, which no input of the
    /// macro holds, so a second worktree shares the result.
    Compile {
        backend: Option<&'a Path>,
        /// Whether it gets an entry of the root `[env]` only after a question ([`super::Exec::requests`]).
        requests: bool,
        /// The member directory of a compile that runs Clippy, and whether it is a Cargo trial, which runs Clippy
        /// against the original manifests.
        clippy: Option<(&'a Path, bool)>,
        #[cfg(windows)]
        draft: Option<&'a crate::sys::process::DraftSource>,
    },
    /// A test, and whether rustdoc compiles and starts it ([`Asked::place`]).
    Test(bool),
    /// A compiler that a build script starts (`programs.rs`). It keys as a compile does. Each path that it wrote is a
    /// part of its result, so no write keeps the result in the workspace.
    Program(&'a [u8]),
    /// A draft: its view, its write rule (the directories that it writes, and those that the kernel keeps), the
    /// refusal that the read finds, and whether the action is a compile ([`Scope::Compile`]), with its known backend.
    Candidate(
        &'a crate::engine::inputs::Candidate,
        (&'a [PathBuf], &'a [PathBuf]),
        &'a mut Option<Diagnostic>,
        (bool, Option<&'a Path>),
        #[cfg(windows)] Option<&'a crate::sys::process::DraftSource>,
    ),
}

impl Scope<'_> {
    /// Only tests accept a missing end on proof of process exit. Build scripts still distinguish a crash
    /// from a supervisor kill. A completed frame and the event of a write survive a kill.
    /// The writer can exit during the first read. Check the bytes again after the last writer leaves.
    fn finished(&self, pid: u32, path: &Path, bytes: &[u8], budget: &rt::Budget) -> bool {
        if !matches!(self, Self::Test(_)) || pid == 0 {
            return false;
        }
        #[cfg(not(target_os = "linux"))]
        return crate::sys::process::gone(pid) && record(path, budget).is_ok_and(|last| &*last == bytes);

        // A Linux PID can belong to another namespace. Compare through the locked file itself.
        // The parsed bytes include the length. Any new reservation changes the header.
        #[cfg(target_os = "linux")]
        {
            let Ok(mut file) = std::fs::File::open(path) else {
                return false;
            };
            if file.try_lock().is_err() {
                return false;
            }
            let mut block = [0; 8192];
            let Ok(_held) = budget.reserve(bytes.len().min(block.len())) else {
                return false;
            };
            bytes.chunks(block.len()).all(|part| {
                let buf = &mut block[..part.len()];
                file.read_exact(buf).is_ok() && buf == part
            })
        }
    }

    /// Whether the action is a compile, whose tools key only the kind of a path from a metadata reply.
    fn compiles(&self) -> bool {
        matches!(self, Self::Compile { .. } | Self::Candidate(_, _, _, (true, _), ..)) || self.program()
    }

    /// Whether the run is one of a compiler that a build script starts.
    fn program(&self) -> bool {
        matches!(self, Self::Program(_))
    }
}

/// Reads run records with `prefix`, from process `0` through each process start recorded there. Each path of `needed`
/// must be in the trace: a path that the trace misses is a gap of the tracer, so the run is not tracked. `source` and
/// `skip` are those that the tracer received ([`Tracer::observation`]). The run started at `started`, by the clock that
/// stamps a change of a file.
pub(super) fn read(
    tracer: &Tracer,
    prefix: &Path,
    place: Place<'_>,
    needed: &[PathBuf],
    (source, skip, served): (Option<&Path>, Option<&Path>, Option<&Path>),
    (started, mut scope): (i64, Scope<'_>),
) -> Trace {
    // Under the trace of an outer subrosa, this subrosa gives that tracer what the run did ([`delegate`]).
    let mut seen = Seen {
        started,
        // Windows already records the compiler as a child of this process in the outer trace.
        delegated: (crate::sys::tracer::traced() && !(cfg!(windows) && scope.program())).then(Vec::new),
        ..Seen::default()
    };
    let (sources, skipped) = (
        source.map(sources).unwrap_or_default(),
        skip.map(sources).unwrap_or_default(),
    );
    let killed = killed(prefix);
    // The checkout of the root, or the root alone: the tree that a second writer of the project changes.
    let checkout = fs::slashed_bytes(place.1.unwrap_or(place.0)).into_owned();
    let root = fs::slashed_bytes(place.0).into_owned();
    // Whether `path` is the root or a directory above it.
    let above =
        |path: &[u8]| after(&root, path).is_some_and(|rest| rest.is_empty() || rest[0] == b'/' || path.ends_with(b"/"));
    let view = served.map(|dir| [fs::slashed_bytes(dir).as_ref(), b"/"].concat());
    let in_view = |path: &[u8]| view.as_ref().is_some_and(|dir| after(path, dir).is_some());
    #[cfg(windows)]
    let draft = match &scope {
        Scope::Candidate(.., source) | Scope::Compile { draft: source, .. } => *source,
        _ => None,
    };
    let requests = matches!(scope, Scope::Action(_) | Scope::Compile { requests: true, .. });
    // Each start of a run of another subrosa by the name of its program and its prefix, each prefix whose run that
    // subrosa gave, and each image that became the program of such a run with no end in its record.
    let (mut opened, mut closed, mut handed) = (Vec::new(), Vec::new(), Vec::new());
    let root_token = match scope {
        Scope::Program(token) => token,
        _ => b"0",
    };
    let mut pending = vec![(root_token.to_vec(), None, !matches!(scope, Scope::Test(true)))];
    while let Some((token, start, own)) = pending.pop() {
        let Some(token_name) = native::name(&token) else {
            seen.missed("a record of its trace does not read".to_owned());
            continue;
        };
        let mut path = prefix.as_os_str().to_owned();
        path.push(&*token_name);
        let bytes = match record(Path::new(&path), &tracer.budget) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                seen.no_record(&token, start, tracer, &scope);
                continue;
            }
            Err(error) => {
                seen.missed(format!("its trace does not read: {error}"));
                continue;
            }
        };
        let Some(record) = trace::parse(&bytes) else {
            seen.missed("a record of its trace does not read".to_owned());
            continue;
        };
        // A reason names a program by its file name, and a path as an observed set names it.
        if token == root_token {
            seen.process = Some(record.process.0);
        }
        let program = (native::name(record.program).as_deref().map(Path::new))
            .and_then(|program| Some(program.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_default();
        // A later library can call through code of the start. Bind its environment and metadata reads
        // unless the compiler loaded its own backend. A direct read keeps its mark in either case.
        let compile = scope.compiles()
            && !record.unattributed
            && !record.events.iter().any(|event| {
                let Event::MetadataLibrary(path) = event else {
                    return false;
                };
                let known = match &scope {
                    Scope::Compile { backend, .. } | Scope::Candidate(_, _, _, (_, backend), ..) => *backend,
                    Scope::Action(_) | Scope::Test(_) => None,
                    Scope::Program(_) => None,
                };
                !(token == root_token && known.is_some() && native::name(path).as_deref().map(Path::new) == known)
            });
        if scope.compiles() && !compile {
            seen.asked.loaded = true;
            seen.variables.insert(String::new());
        }
        if record.unverified && !compile {
            seen.impure.get_or_insert_with(|| {
                let Some((query, raw)) = record.refusal else {
                    return format!("`{program}` received native file metadata that its trace cannot validate");
                };
                let path = native::name(raw).filter(|name| !name.is_empty());
                let path = path.as_deref().map(Path::new).map(|path| name(place, path));
                let target = path.map_or_else(String::new, |path| format!(" for `{}`", path.display()));
                format!(
                    "`{program}` received metadata that subrosa cannot validate from {:?}{target} (class {}, status 0x{:08x}, capacity {}, flags 0x{:x})",
                    query.api, query.class, query.status, query.capacity, query.flags
                )
            });
        }
        if record.missed {
            seen.missed(format!("the record of `{program}` misses an event"));
        }
        seen.unsampled |= record.unsampled || record.missed;
        // subrosa starts a developer tool of macOS in place of its launcher. The parent of the tool is that of the launcher.
        let launches = |start: &&Started| {
            let sr = crate::sys::process::program().map(|sr| native::bytes(sr.as_os_str()));
            start.program != record.program && sr.is_some_and(|sr| *sr == *record.program)
        };
        let caller = (start.as_ref().filter(launches)).map_or_else(|| program.clone(), |start| start.parent.clone());
        let parent = start.as_ref().map(|start| start.parent.as_str());
        let linker = linker(&record, parent, tracer.entered.as_deref());
        let named = start.as_ref().is_some_and(|start| names_its_draft(&record, start));
        (seen.clock, seen.entropy) = (
            seen.clock || record.clock && !linker,
            seen.entropy || record.entropy && !named,
        );
        seen.asked = seen.asked.and(Asked::of(&record, linker, own));
        seen.sockets.begin(record.process);
        // The tree killed a process that ran past the linger after its first process ended. Its record
        // holds each event up to the kill, so the kill ends it. An image whose last event starts a run of another
        // subrosa became the program of that run, as the start helper of a nested subrosa does, once that subrosa gives
        // the run.
        let (ended, failed) = record.starts();
        if !ended && scope.finished(record.process.0, Path::new(&path), &bytes, &tracer.budget) {
            // No final library scan. Bind every location and environment read. Never invent a socket close:
            // without a closing time, Sockets::reach cannot prove that two connections overlapped.
            seen.asked = Asked {
                environ: true,
                loaded: true,
                named: true,
                place: true,
            };
        } else if !ended && !killed.contains(&record.process) {
            match record.events.last() {
                Some(Event::Foreign(prefix)) => handed.push((program.clone(), prefix.to_vec())),
                _ => seen.missed(format!("`{program}` ended before its record")),
            }
        }
        // Self-named image records indicate starts through unobserved C-library calls, such as `/bin/sh` inside
        // `system`. No start event names the program, so its own record does.
        if token.contains(&b'~') && !record.program.is_empty() {
            seen.started(record.program, (compile, requests), &checkout);
        }
        // The tracer of this subrosa saw no start of the image, so the program of each image is an input of its run.
        if let Some(events) = seen.delegated.as_mut().filter(|_| !record.program.is_empty()) {
            put(events, b'R', record.program);
        }

        // Each directory of a listing of the record, and its listings that no digest of their query covers
        // ([`trace::Call::Listing`]). The digest of a query keys only the entries that it returned. A listing of a
        // query that did not end keys each entry of the directory.
        let mut listings = FastMap::<&[u8], isize>::default();
        for event in record.events {
            match event {
                Event::Read(held, path) => {
                    seen.opened(path, held);
                    if seen.first(b'R', path) {
                        seen.path(path, Look::Content);
                    }
                }
                // Only a test runs again after an update of a library of the system. A compile or a script keeps its
                // result, as with Cargo.
                Event::Mapped(path) => {
                    if matches!(scope, Scope::Test(_)) && seen.first(b'R', path) {
                        seen.path(path, Look::Content);
                    }
                }
                // `dsymutil` lists each directory above its output, up to `/`, for the bundle of an application that gives the
                // debug data its name. CoreFoundation looks for these names there. No other entry is an input.
                Event::Listed(_, dir) if program == "dsymutil" => {
                    let dir = dir.strip_suffix(b"/").unwrap_or(dir);
                    for name in [&b"Contents"[..], b"Info.plist", b"Resources", b"Support Files"] {
                        let path = [dir, b"/", name].concat();
                        let there = native::name(&path).is_some_and(|path| Path::new(&path).exists());
                        let found = if there { Found::Entry } else { Found::Absent };
                        if seen.first(b"SAD"[found as usize], &path) {
                            seen.kind(&path, found);
                        }
                    }
                }
                Event::Listed(held, path) => {
                    seen.opened(path, held);
                    if !compile {
                        *listings.entry(path).or_default() += 1;
                    } else if seen.first(b'L', path) {
                        seen.path(path, Look::Entries);
                    }
                }
                Event::Metadata(call, validation, later, value, path) => {
                    #[cfg(windows)]
                    if token != root_token && draft.is_some_and(|source| source.names(path)) {
                        seen.missed("a child queried the projected source outside its compiler".to_owned());
                    }
                    if call == trace::Call::Listing {
                        // A compile keys the entries of the directory, as its tools take them (`L`).
                        if compile {
                            continue;
                        }
                        let dir = path
                            .iter()
                            .rposition(|&byte| byte == b'/')
                            .map_or(path, |at| &path[..at]);
                        *listings.entry(dir).or_default() -= 1;
                    }
                    // A tool of the toolchain puts no extended attribute into its outputs. A served file has none.
                    if call.attribute() && (compile && !later || in_view(path)) {
                        continue;
                    }
                    if compile && (!later || above(path)) || in_view(path) {
                        // A compiler takes the kind of the path from a reply, and no other field. A served file keys
                        // its text ([`crate::view::Answer`]). A sample of the tracer is no reply.
                        if matches!(validation, trace::Validation::Repeat | trace::Validation::Compare) {
                            match Found::of(value) {
                                // Windows gives the fields of each entry in the reply of a listing. The key of the
                                // entries of the directory holds the kind of each of them.
                                #[cfg(windows)]
                                Some(Found::Entry) if seen.listed(path) => {}
                                Some(found) if seen.first(b"SAD"[found as usize], path) => seen.kind(path, found),
                                Some(_) => {}
                                None => seen.missed(format!("a lookup of `{program}` gave a status with no class")),
                            }
                        }
                        continue;
                    }
                    seen.replied((call, validation, later), value, path, &checkout);
                }
                #[cfg(windows)]
                Event::Projected {
                    volume,
                    id,
                    changed,
                    path,
                } if token == root_token
                    && draft.is_some_and(|source| source.matches(record.process, path, volume, id, changed)) =>
                {
                    seen.projected = Some(path.as_bytes().to_vec());
                }
                Event::Projected { path, .. } => {
                    seen.missed(format!("its draft did not validate the handle of `{path}`"))
                }
                Event::Examined(path) if seen.first(b'S', path) => seen.kind(path, Found::Entry),
                Event::Absent(path) if seen.first(b'A', path) => seen.kind(path, Found::Absent),
                Event::Denied(path) if seen.first(b'D', path) => seen.kind(path, Found::Denied),
                Event::Refused(path) if seen.first(b'U', path) => seen.path(path, Look::Rights),
                Event::Examined(_) | Event::Absent(_) | Event::Denied(_) | Event::Refused(_) => {}
                // A hard link reads the file, and it moves the change time of the file. So the file is an input, and
                // the late-read check takes its modification time in place of its change time.
                Event::Linked(path) => {
                    if seen.first(b'R', path) {
                        seen.path(path, Look::Content);
                    }
                    if let Some(path) = seen.exact(path) {
                        seen.linked.insert(path);
                    }
                }
                // The tracer records no path under a prefix of `SUBROSA_TRACE_SKIP`, so each write is outside the store,
                // or below the private copy of the package of the run. Such a write is no effect of a result: the run
                // keeps its copy.
                Event::Written(path, _) if sources.iter().any(|source| after(path, source.as_bytes()).is_some()) => {
                    seen.source = true;
                }
                // A write of a skipped directory itself, such as the open of an unnamed file with `O_TMPFILE` in the
                // private temporary directory of a test case, makes no entry outside it.
                Event::Written(path, _)
                    if (skipped.iter()).any(|dir| after(path, dir.trim_end_matches('/').as_bytes()) == Some(b"")) => {}
                Event::RefusedWrite(path) => {
                    if seen.first(b'V', path) {
                        if let Some(events) = &mut seen.delegated {
                            put(events, b'V', path);
                        }
                        if seen.refused.len() < REFUSED {
                            seen.refused
                                .extend(native::name(path).map(|path| PathBuf::from(&*path)));
                        }
                    }
                    // A generator can handle a failed write. Its exit status cannot establish a verdict for the draft.
                    // The lock of the index is optional for a Git that only reads, such as `git describe --dirty`.
                    if let Scope::Candidate(_, (writes, keeps), refused, ..) = &mut scope
                        && refused.is_none()
                        && let Some(path) = seen.exact(path)
                        && !path.ends_with("index.lock")
                        && !super::action::refused(vec![path.clone()], writes, keeps).is_empty()
                    {
                        **refused = Some(
                            Diagnostic::error(
                                "SR5038",
                                format!("the private check could not write `{}`", path.display()),
                            )
                            .help("write generated files to `OUT_DIR` or check the saved workspace"),
                        );
                    }
                }
                Event::Written(path, made) => {
                    if let Some(path) = seen.exact(path) {
                        if made == Some(trace::Made::Link) {
                            seen.links.insert(path.clone());
                        }
                        if seen.local.is_none() && !scope.program() && !seen.written.contains_key(&path) {
                            seen.outside.push((program.clone(), path.clone()));
                        }
                        let directory = made == Some(trace::Made::Directory);
                        *seen.written.entry(path).or_default() += if directory { 1 } else { -1 };
                    }
                }
                Event::Updated(held, path) => {
                    if let Some(path) = seen.exact(path) {
                        seen.updates.push((path, held, program.clone()));
                    }
                }
                Event::Variable(b"", _) if linker => {}
                // No action gets a variable whose name is not UTF-8 (`Variables`), so a read of one finds it unset in
                // each run. The test launch decides which variables the jobserver supplies.
                Event::Variable(name, late)
                    if matches!(scope, Scope::Test(_))
                        || (name != trace::JOBSERVER_VARIABLE.as_bytes()
                            && name != crate::sys::rt::ADMISSION_ROOT.as_bytes()) =>
                {
                    if let Ok(name) = std::str::from_utf8(name) {
                        if late && !linker {
                            seen.asked.named = true;
                            seen.asked.place |= !own;
                        }
                        if !seen.variables.contains(name) {
                            seen.variables.insert(name.to_owned());
                        }
                        if asks(scope.compiles(), (token == root_token, &program), (name, late)) {
                            match seen.asked_by_code.get_mut(name) {
                                Some(only) => *only &= late,
                                None => {
                                    seen.asked_by_code.insert(name.to_owned(), late);
                                }
                            }
                        }
                    }
                }
                Event::Variable(..) => {}
                Event::Searched(name) => {
                    if let Some(name) = seen.native(name) {
                        seen.searched.push(name.into_owned());
                    }
                }
                // A socket can reach past the tree, also before a connect names its address.
                Event::Socket(b"socket") => seen.socket(format!("`{program}` opened a socket")),
                Event::Socket(address) => {
                    let address = String::from_utf8_lossy(address);
                    seen.socket(format!("`{program}` connected to `{address}`"));
                }
                Event::Opened(socket) => {
                    seen.sockets.open(&program, socket);
                }
                Event::Listened(socket) => seen.sockets.listen(socket),
                Event::Joined(joined) => seen.sockets.join(&program, &joined),
                Event::Closed(socket, time) => seen.sockets.close(socket, time),
                Event::Peer(process, start) => seen.sockets.peers.push((program.clone(), (process, start))),
                Event::Start(start) if telemetry(start.program, &program) => {}
                Event::Start(start) if !failed.contains(start.token) => {
                    // A program below a directory that the trace leaves out is no input: the private temporary
                    // directory of a test case holds only what the run made, as each binary that rustdoc links for
                    // its doctests.
                    let made = (skipped.iter()).any(|dir| after(start.program, dir.as_bytes()).is_some());
                    if !start.program.is_empty() && !made {
                        seen.started(start.program, (compile, requests), &checkout);
                    }
                    let started = native::name(start.program);
                    let stem = started.as_deref().and_then(|name| Path::new(name).file_stem());
                    if matches!(scope, Scope::Action(_)) && stem.is_some_and(|stem| stem.eq_ignore_ascii_case("cargo"))
                    {
                        seen.cargo.push(arguments(&start.args));
                    }
                    pending.push((
                        start.token.to_vec(),
                        Some(Started {
                            parent: caller.clone(),
                            dir: start.dir.to_vec(),
                            program: start.program.to_vec(),
                            args: start.args.iter().map(|arg| arg.to_vec()).collect(),
                            interpreter: start.interpreter.map(<[u8]>::to_vec),
                        }),
                        own || made,
                    ));
                }
                Event::Took(name) => pending.push((name.to_vec(), None, own)),
                // A process started a run of another subrosa, which gives what that run did in the events before its
                // `O`, in the record of the process of that subrosa.
                Event::Foreign(prefix) => opened.push((program.clone(), prefix.to_vec())),
                Event::Observed(prefix) => closed.push(prefix.to_vec()),
                Event::MetadataLibrary(_) | Event::Start(_) | Event::Failed(_) | Event::End => {}
            }
        }
        for (dir, open) in listings {
            if open > 0 && seen.first(b'L', dir) {
                seen.path(dir, Look::Entries);
            }
        }
    }
    if let Some(reason) = seen.sockets.reach() {
        seen.socket(reason);
    }
    for (program, prefix) in &handed {
        if !closed.contains(prefix) {
            seen.missed(format!("`{program}` ended before its record"));
        }
    }
    // A prefix names one run of another subrosa, whose records that subrosa read whole: its `O` closes each `G` of the
    // prefix. A start can show twice, as when the C library calls one hooked function inside another.
    for (program, prefix) in opened {
        if !closed.contains(&prefix) {
            seen.missed(format!(
                "`{program}` started a run of another subrosa, which gave none of it"
            ));
        }
    }
    #[cfg(windows)]
    if draft.is_some() && seen.projected.is_none() {
        seen.missed("the compiler did not finish its protected source read".to_owned());
    }
    let case = matches!(scope, Scope::Test(_));
    let (trace, delegated) = seen.finish(tracer, place, needed, (&skipped, served), scope);
    if let Some(events) = delegated {
        delegate(prefix, &trace, &events, case);
    }
    trace
}

/// Whether `record` is a link whose read of the time of day reaches no output. Its output holds no time: two links of
/// equal inputs give equal bytes.
///
/// On Linux, that is the linker of the host, `/usr/bin/ld` or `/usr/bin/ld.bfd`, that `collect2` of GCC (`parent`)
/// started. GNU ld reads the time of day once in each link. The ELF file that it writes holds no time. It loads the
/// plugin of GCC, which imports the environment to start `lto-wrapper`. The linker of another target, such as the PE
/// linker of MinGW, has another path.
///
/// On macOS, that is a link of the tools of Xcode in the developer directory `developer`: its `ld`, or its `clang`
/// that `rustc` (`parent`) started as its linker and that read no file outside the directory. `ld` reads the time in a
/// static initializer of libLTO and for an event of CoreAnalytics, and `clang` reads it in a static initializer. A
/// link driver starts `ld` and writes no file. A Mach-O file that `ld` writes holds no time. A `clang` that compiles a
/// source reads it, and can expand `__DATE__` from the time.
fn linker(record: &trace::Record<'_>, parent: Option<&str>, developer: Option<&Path>) -> bool {
    if parent == Some("collect2") && matches!(record.program, b"/usr/bin/ld" | b"/usr/bin/ld.bfd") {
        return true;
    }
    let Some(developer) = developer.map(|dir| native::bytes(dir.as_os_str())) else {
        return false;
    };
    let inside = |path: &[u8]| after(path, &developer).is_some_and(|rest| rest.first() == Some(&b'/'));
    let name = record.program.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    let read_outside = || (record.events.iter()).any(|event| matches!(event, Event::Read(_, path) if !inside(path)));
    inside(record.program)
        && match name {
            b"ld" => true,
            b"clang" | b"clang++" => parent == Some("rustc") && !read_outside(),
            _ => false,
        }
}

/// Whether `record` is a link of the `rust-lld` of a toolchain, which its `ld.lld` became at `start`. rustc links each
/// program of Linux x64 with it. It reads `/dev/urandom` for the name of the draft of its output, and no byte of the
/// output depends on that name. `--build-id=uuid` writes a random number into the output, and a file of arguments (`@`)
/// can hold that option.
fn names_its_draft(record: &trace::Record<'_>, start: &Started) -> bool {
    let plain = |arg: &Vec<u8>| !arg.starts_with(b"@") && !arg.ends_with(b"build-id=uuid");
    start.parent == "ld.lld" && record.program.ends_with(b"/bin/rust-lld") && start.args.iter().all(plain)
}

/// Whether `program` is `VCTIP.EXE`, which the compiler and the linker of Microsoft (`parent`) start to send telemetry.
/// It gives them nothing, so no output depends on it. Another helper can write the cache of the telemetry service at
/// any time, so a run that keyed the cache would fail, or run again for nothing.
fn telemetry(program: &[u8], parent: &str) -> bool {
    let name = program.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    name.eq_ignore_ascii_case(b"VCTIP.EXE")
        && (parent.eq_ignore_ascii_case("cl.exe") || parent.eq_ignore_ascii_case("link.exe"))
}

/// Gives the tracer of this subrosa what the run with records at `prefix` did, as `events` in the form of a record, so
/// the record of this subrosa holds it, and its `G` of the run gets its `O` (`sr_observe` of the tracer). So the run of
/// an outer subrosa that started this one can keep its result. A partial trace retains metadata replies and write refusals.
/// The run of a test `case` gives its clock and its entropy, which keep
/// its own pass from reuse too. An action gives neither: subrosa reuses it by its inputs.
fn delegate(prefix: &Path, trace: &Trace, events: &[u8], case: bool) {
    let flags = match (trace.purity == Purity::Tracked, case) {
        (false, _) => trace::UNVERIFIED,
        (true, true) => (u32::from(trace.clock) * trace::CLOCK) | (u32::from(trace.entropy) * trace::ENTROPY),
        (true, false) => 0,
    } | (u32::from(trace.unsampled) * trace::UNSAMPLED)
        | trace.asked.flags();
    let prefix = native::bytes(prefix.as_os_str());
    crate::sys::tracer::observe(trace::OBSERVATION, &prefix, events, flags);
}

/// The caller's tracer observes this open in its own Cargo view. It can stand for the nested read only for equal bytes.
fn read_for_caller(requested: &Path, served: &Path) -> io::Result<bool> {
    let Some((file, _)) = fs::open_regular(requested)? else {
        return Ok(false);
    };
    let Some((source, metadata)) = fs::open_regular(served)? else {
        return Ok(false);
    };
    fs::equal_bytes(&source, &file, metadata.len())
}

/// Adds to `events` the event `tag` of `field`, in the form of a record.
fn put(events: &mut Vec<u8>, tag: u8, field: &[u8]) {
    events.push(tag);
    events.extend_from_slice(field);
    events.push(0);
}

/// Each process that the tree of the run with records at `prefix` killed at the end of its linger, by its ID and its
/// start time ([`trace::KILLED`]). None when the tree killed none, or when the file does not read.
fn killed(prefix: &Path) -> FastSet<(u32, u64)> {
    let mut path = prefix.as_os_str().to_owned();
    path.push(trace::KILLED);
    let mut bytes = Vec::new();
    let read = std::fs::File::open(&path).and_then(|file| file.take(1 << 20).read_to_end(&mut bytes));
    (read.ok().and_then(|_| trace::processes(&bytes)).into_iter().flatten()).collect()
}

/// Whether the code of the build asks for the variable `name`, which `program` read: the first program of the run at
/// the `root`, or one below it. Code that the program loaded after its start read a `late` name. The program of a script
/// and what it starts ask for each name, other than a tool for the variables of the session, and rustc for its own. A
/// library that the script loads is a tool too: `bindgen` loads libclang, which asks for `PWD`. The libraries of macOS are
/// there from the start, so the name shows their questions ([`super::shell::macos`]). A `compile` asks through a proc
/// macro, which rustc loads late, and dep-info names what `env!` and `option_env!` read. rustdoc writes no dep-info, so
/// its own reads count too, other than those that it does at each start.
fn asks(compile: bool, (root, program): (bool, &str), (name, late): (&str, bool)) -> bool {
    let session = super::shell::session(name);
    match (compile, Path::new(program).file_stem().and_then(OsStr::to_str)) {
        (true, Some("rustdoc")) => root && (late || !session && name != "CI"),
        (true, _) => root && late,
        (false, Some("rustc")) => late && !session,
        (false, _) => root && !late && !super::shell::macos(name) || !session,
    }
}

/// Each path that a process of the run with records at `prefix` wrote, and that the host refused (`V`), as the process
/// named it, at most [`REFUSED`]. Calls `asked` for each variable that the code of the build asked for, with whether code
/// that came later did ([`asks`]). Only a readable record explains a failure.
pub(super) fn refused(
    prefix: &PathBuf,
    compile: bool,
    budget: &rt::Budget,
    mut asked: impl FnMut(&str, bool),
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for (path, bytes) in records(std::slice::from_ref(prefix), budget) {
        let Some(record) = trace::parse(&bytes) else { continue };
        let root = after(
            path.as_os_str().as_encoded_bytes(),
            prefix.as_os_str().as_encoded_bytes(),
        ) == Some(b"0");
        let program = native::name(record.program).unwrap_or_default();
        for event in record.events {
            match event {
                Event::Variable(name, late) => {
                    if let Ok(name) = std::str::from_utf8(name)
                        && asks(compile, (root, &program.to_string_lossy()), (name, late))
                    {
                        asked(name, late);
                    }
                }
                Event::RefusedWrite(path) if paths.len() < REFUSED => {
                    let path = native::name(path).map(|path| PathBuf::from(&*path));
                    paths.extend(path.filter(|path| !paths.contains(path)));
                }
                _ => {}
            }
        }
    }
    paths
}

/// Whether a run with records at one of `prefixes` wrote an entry of the directory `dir`. A process that still runs has
/// each write in its record before the call, and a record that misses an event can miss that write.
fn wrote(prefixes: &[PathBuf], dir: &Path, budget: &rt::Budget) -> bool {
    let mut parents = FastSet::default();
    for (_, bytes) in records(prefixes, budget) {
        let Some(record) = trace::parse(&bytes).filter(|record| !record.missed) else {
            return true;
        };
        for event in record.events {
            if let Event::Written(path, _) = event
                && let Some(path) = native::name(path)
            {
                parents.extend(Path::new(&*path).parent().map(Path::to_owned));
            }
        }
    }
    fs::real(dir).is_ok_and(|dir| (parents.iter()).any(|parent| fs::real(parent).is_ok_and(|parent| parent == dir)))
}

/// Each readable record of the runs with records at `prefixes`, which one directory holds, with its path.
fn records(prefixes: &[PathBuf], budget: &rt::Budget) -> impl Iterator<Item = (PathBuf, rt::Bytes)> {
    let dir = prefixes.first().and_then(|prefix| prefix.parent());
    let entries = dir.map(std::fs::read_dir).into_iter().flatten().flatten().flatten();
    (entries.map(|entry| entry.path()))
        .filter(|path| {
            let path = path.as_os_str().as_encoded_bytes();
            (prefixes.iter()).any(|prefix| path.starts_with(prefix.as_os_str().as_encoded_bytes()))
        })
        .filter_map(|path| record(&path, budget).ok().map(|bytes| (path, bytes)))
}

/// The most paths that [`refused`] gives.
pub(super) const REFUSED: usize = 16;

/// The bytes of the record at `path`, which `budget` admits: its header, and each byte up to its length
/// ([`trace::length`]), which the bound of a record caps. A record past the free bytes of `budget` does not read. On
/// Windows the file then takes that length: the job of its process is empty, and Windows refuses a new length while a
/// process that left the job still maps the record. On Unix a process that left its group can still map its record,
/// and a shorter file would end it at its next event, so the sparse file keeps its size there.
fn record(path: &Path, budget: &rt::Budget) -> io::Result<rt::Bytes> {
    let file = std::fs::File::options().read(true).write(cfg!(windows)).open(path)?;
    let mut header = [0; trace::HEADER];
    #[cfg(unix)]
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut header, 0)?;
    #[cfg(not(unix))]
    (&file).read_exact(&mut header)?;
    let length = trace::length(&header).ok_or_else(|| io::Error::other("its header is not that of a record"))?;
    #[cfg(not(unix))]
    std::io::Seek::rewind(&mut &file)?;
    let bytes = budget.read((&file).take(length as u64), length as u64)?;
    // A record that keeps its size keeps the disk of its pages until its operation ends, and it reads as whole. While
    // a process that left the job maps the record, the new length fails, and the record keeps its size.
    #[cfg(windows)]
    drop(file.set_len(length as u64));
    Ok(bytes)
}

/// The arguments of a start after the name of its program. The tracer of Windows gives the command line in one field.
fn arguments(args: &[&[u8]]) -> Vec<String> {
    let args = args.iter().map(|arg| String::from_utf8_lossy(arg).into_owned());
    #[cfg(windows)]
    let args = args.flat_map(|line| {
        let words = crate::format::response::parse_windows(&line.encode_utf16().collect::<Vec<_>>());
        words.into_iter().map(|word| String::from_utf16_lossy(&word))
    });
    args.skip(1).collect()
}

/// Whether the file `program` is a script, whose first line names its interpreter.
pub(super) fn script(program: &[u8]) -> bool {
    let mut start = [0; 2];
    let file = native::name(program).and_then(|path| std::fs::File::open(&*path).ok());
    file.is_some_and(|mut file| file.read_exact(&mut start).is_ok()) && start == *b"#!"
}

/// What the parent saw before a child could remove its script.
struct Started {
    parent: String,
    dir: Vec<u8>,
    program: Vec<u8>,
    args: Vec<Vec<u8>>,
    interpreter: Option<Vec<u8>>,
}

/// The events of each record of a run, merged.
#[derive(Debug, Default)]
struct Seen {
    /// When the run started, by the clock that stamps a change of a file (ns since the Unix epoch).
    started: i64,
    process: Option<u32>,
    missing_child: bool,
    /// Up to eight distinct child starts without records. One more entry marks omissions.
    gaps: BTreeSet<String>,
    /// The first socket that can reach past the tree of the run.
    external_socket: Option<String>,
    /// Each event of a path, by its tag and its bytes. The processes of a run observe the same paths many times: each
    /// compile of a C build script looks for each header in each directory. A repeat costs one lookup.
    events: FastSet<Vec<u8>>,
    /// The key of the event that [`Seen::first`] looks up, which keeps its capacity.
    key: Vec<u8>,
    paths: Vec<(PathBuf, Look)>,
    /// What the opens of each path show of its file together ([`agreed`]), by the bytes of the path in the record.
    held: FastMap<Vec<u8>, Option<trace::Held>>,
    found: [FastSet<PathBuf>; 3],
    metadata: BTreeMap<trace::Call, FastMap<Vec<u8>, fs::Reply>>,
    /// Each other state of a lookup that the run saw, by a later reply or by a sample before a write.
    varied: BTreeMap<trace::Call, FastMap<Vec<u8>, Vec<fs::Reply>>>,
    /// Each state of a directory that a process of the run made: the sample after it changed an entry.
    made: FastSet<(trace::Call, B3)>,
    unsampled: bool,
    /// The single unchanged input whose root compiler completed its protected read.
    #[cfg(windows)]
    projected: Option<Vec<u8>>,
    /// The name of each program that a process searched `PATH` for.
    searched: Vec<OsString>,
    /// Each path that a process wrote: the calls that made a directory there, less each other write. A removal is a
    /// write. So the count of a directory is below 0 when the run took away one that it did not make.
    written: FastMap<PathBuf, i64>,
    /// Each of them at which a process made a link.
    links: FastSet<PathBuf>,
    /// Each of them that a process wrote before another effect kept the result in its workspace, with that program.
    outside: Vec<(String, PathBuf)>,
    /// Each open of a file to read it and to change it: the path, what the open gave of the file, and the program.
    updates: Vec<(PathBuf, trace::Held, String)>,
    /// As in [`Trace::refused`].
    refused: Vec<PathBuf>,
    /// Each path that a process linked: an input whose change time the run moved.
    linked: FastSet<PathBuf>,
    variables: FastSet<String>,
    asked_by_code: FastMap<String, bool>,
    /// Each program that ran with no record: its directory, its path, and the bytes of its arguments.
    untraced: Vec<(PathBuf, PathBuf, Vec<Vec<u8>>)>,
    /// What the key of a build script holds in the place of their records.
    system: BTreeSet<(&'static str, Look)>,
    cargo: Vec<Vec<String>>,
    /// The first effect that keeps the result in its workspace, and the first that keeps no result.
    local: Option<String>,
    impure: Option<String>,
    /// A record, event, or path is missing. The draft cannot check every input that the process observed.
    incomplete: Option<String>,
    source: bool,
    clock: bool,
    entropy: bool,
    asked: Asked,
    /// The events of the run for the tracer of this subrosa, when one traces it ([`delegate`]).
    delegated: Option<Vec<u8>>,
    /// The sockets of the run that can stay inside its tree.
    sockets: Sockets,
}

/// The sockets of a run that can stay inside its tree: each socket of the internet, and the peer of each Unix stream
/// socket. A socket of the internet stays inside when it listened, or when each connection of it has a mirror: a
/// connection of the trace with the reversed pair of addresses, which was open at a time when it was open too. A pair of
/// addresses is that of one connection at a time, so the mirror is its peer. A listener exchanges no data, and each
/// socket that an accept gives has its own connection.
///
/// A datagram socket of Unix has no such pair. It stays inside when each send of it goes to an address that a datagram
/// socket of the run holds then, and when each datagram that it took comes from an address that sent to it before. An
/// address is that of one socket at a time, but the trace does not see who held it before that socket.
///
/// Each other socket of the internet can reach past the tree: a datagram socket with no event of a datagram, a failed
/// connect, which depends on what holds the address, and a call that the tracer does not see, such as `connectx` of
/// macOS, which connects a socket with no event. A Unix stream socket stays inside when its peer is the process of a
/// record of the trace.
#[derive(Debug, Default)]
struct Sockets {
    /// Each socket of the internet.
    each: Vec<Socket>,
    /// Each connection and each event of a datagram socket, in the order of the records.
    joins: Vec<Join>,
    /// The socket of each descriptor in the record that the reader reads.
    live: FastMap<u64, usize>,
    /// The peer process of each Unix stream socket, by its ID and its start time, with the program of its image.
    peers: Vec<(String, (u32, u64))>,
    /// The process of each record of the run.
    processes: FastSet<(u32, u64)>,
}

/// A socket of the internet.
#[derive(Debug)]
struct Socket {
    program: String,
    /// Whether the record tells with whom it exchanges data: it listened, which exchanges none, or it has a peer.
    known: bool,
    /// Its last connection in [`Sockets::joins`], or the first event of a datagram socket.
    open: Option<usize>,
}

/// A connection of a socket of the internet: its socket, its addresses, and its times of the monotonic clock of the
/// host. It is open from `from` up to `to`: the next connect of its socket, or its close. With no `to`, the record
/// shows it open at `from` alone. An event of a datagram socket has the same form: its first one is open up to the close.
#[derive(Debug)]
struct Join {
    contact: Contact,
    socket: usize,
    local: SocketAddr,
    remote: SocketAddr,
    from: u64,
    to: Option<u64>,
}

impl Sockets {
    /// The reader starts the record of the process `process`: no descriptor of it names a socket yet.
    fn begin(&mut self, process: (u32, u64)) {
        self.live.clear();
        self.processes.insert(process);
    }

    /// The image of `program` made a socket with the descriptor `socket`, and gives its index. A socket that the
    /// descriptor named before, with no close in the record, keeps no end.
    fn open(&mut self, program: &str, socket: u64) -> usize {
        let at = self.each.len();
        self.live.insert(socket, at);
        self.each.push(Socket {
            program: program.to_owned(),
            known: false,
            open: None,
        });
        at
    }

    /// The socket of the descriptor `socket` listens.
    fn listen(&mut self, socket: u64) {
        if let Some(&at) = self.live.get(&socket) {
            self.each[at].known = true;
        }
    }

    /// The event `joined` of a socket of the image of `program`. An accept makes a socket, and so does another call of a
    /// descriptor that names no socket of the record, such as one that the image got from its parent. A connect ends the
    /// connection before it, as a datagram socket of Windows connects again.
    fn join(&mut self, program: &str, joined: &trace::Joined) {
        let contact = joined.contact;
        let at = match self.live.get(&joined.socket) {
            Some(&at) if contact != Contact::Accept => at,
            _ => self.open(program, joined.socket),
        };
        let (mut local, remote) = (canonical(joined.local), canonical(joined.remote));
        // A socket of IPv6 that names a peer of IPv4 has each address of both.
        if remote.is_ipv4() && local.ip().is_unspecified() {
            local.set_ip(Ipv4Addr::UNSPECIFIED.into());
        }
        let socket = &mut self.each[at];
        socket.known |= contact != Contact::Bind;
        if matches!(contact, Contact::Connect | Contact::Accept) {
            if let Some(last) = socket.open.replace(self.joins.len()) {
                self.joins[last].to.get_or_insert(joined.time);
            }
        } else {
            socket.open.get_or_insert(self.joins.len());
        }
        self.joins.push(Join {
            contact,
            socket: at,
            local,
            remote,
            from: joined.time,
            to: None,
        });
    }

    /// The socket of the descriptor `socket` closes at `time`.
    fn close(&mut self, socket: u64, time: u64) {
        if let Some(at) = self.live.remove(&socket)
            && let Some(open) = self.each[at].open
        {
            self.joins[open].to.get_or_insert(time);
        }
    }

    /// Why a socket of the run can reach past its tree, or `None` when each stays inside it. Two connections were open
    /// at one time when the later start comes before the earlier end. Two readings of one value of the clock have no
    /// order, so they prove nothing.
    fn reach(&self) -> Option<String> {
        if let Some((program, _)) = self.peers.iter().find(|(_, peer)| !self.processes.contains(peer)) {
            return Some(format!(
                "`{program}` connected to a Unix socket of a process outside its tree"
            ));
        }
        // The events by the ports of their two addresses, and by the local port alone, as the port 0 names no peer.
        let mut ports: FastMap<(u16, u16), Vec<&Join>> = FastMap::default();
        for join in &self.joins {
            for remote in [join.remote.port(), 0] {
                ports.entry((join.local.port(), remote)).or_default().push(join);
            }
        }
        let inside = |join: &Join| {
            let of = |port: u16| ports.get(&(join.remote.port(), port)).into_iter().flatten();
            match join.contact {
                Contact::Bind => true,
                Contact::Connect | Contact::Accept => of(join.local.port()).any(|mirror| {
                    matches!(mirror.contact, Contact::Connect | Contact::Accept)
                        && (mirror.local, mirror.remote) == (join.remote, join.local)
                        && (mirror.to.zip(join.to)).is_some_and(|(end, to)| join.from.max(mirror.from) < to.min(end))
                }),
                Contact::Send => of(0).any(|peer| {
                    let open = self.each[peer.socket].open.map(|first| &self.joins[first]);
                    !matches!(peer.contact, Contact::Connect | Contact::Accept)
                        && has(peer.local, join.remote)
                        && open.is_some_and(|open| open.from <= join.from && open.to.is_some_and(|to| join.from < to))
                }),
                Contact::Receive => of(join.local.port()).any(|sent| {
                    sent.contact == Contact::Send
                        && sent.from <= join.from
                        && has(sent.local, join.remote)
                        && has(join.local, sent.remote)
                }),
            }
        };
        if let Some(join) = self.joins.iter().find(|join| !inside(join)) {
            let program = &self.each[join.socket].program;
            return Some(format!("`{program}` connected to `{}` outside its tree", join.remote));
        }
        (self.each.iter())
            .find(|socket| !socket.known)
            .map(|socket| format!("`{}` opened a socket", socket.program))
    }
}

/// Whether a socket of the address `own` takes a datagram to the address `to`. A socket that has each address of its
/// host takes one to loopback. The trace does not tell which other addresses the host has.
fn has(own: SocketAddr, to: SocketAddr) -> bool {
    let every = own.ip().is_unspecified() && own.is_ipv4() == to.is_ipv4();
    own == to || every && to.ip().is_loopback() && own.port() == to.port()
}

/// The one form of the address `address`: an IPv4 address that IPv6 maps is that IPv4 address. So the two ends of one
/// connection compare when one of them is a socket of IPv6 that takes IPv4 too.
fn canonical(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(v6) => v6
            .ip()
            .to_ipv4_mapped()
            .map_or(address, |v4| SocketAddr::from((v4, v6.port()))),
        SocketAddr::V4(_) => address,
    }
}

impl Seen {
    /// Whether the event `tag` of `path` is new in the run.
    fn first(&mut self, tag: u8, path: &[u8]) -> bool {
        self.key.clear();
        self.key.push(tag);
        self.key.extend_from_slice(path);
        !self.events.contains(self.key.as_slice()) && self.events.insert(self.key.clone())
    }

    /// Whether a process of the run listed the directory of `path` before this event.
    #[cfg(windows)]
    fn listed(&mut self, path: &[u8]) -> bool {
        let dir = path
            .iter()
            .rposition(|&byte| byte == b'/')
            .map_or(path, |at| &path[..at]);
        self.key.clear();
        self.key.push(b'L');
        self.key.extend_from_slice(dir);
        self.events.contains(self.key.as_slice())
    }

    /// A process examined the kind of `path`, and found `found`.
    fn kind(&mut self, path: &[u8], found: Found) {
        let Some(path) = self.exact(path) else {
            return;
        };
        self.found[found as usize].insert(path.clone());
        self.paths.push((path, Look::Kind));
    }

    /// A process opened the path that the bytes `path` of a record name, to read or to list it, and the open gave
    /// `held` of it, or no identity.
    fn opened(&mut self, path: &[u8], held: Option<trace::Held>) {
        match self.held.get_mut(path) {
            Some(known) => *known = agreed(*known, held),
            None => {
                self.held.insert(path.to_vec(), held);
            }
        }
    }

    /// A process observed the path that the bytes `path` of a record name, as `look`.
    fn path(&mut self, path: &[u8], look: Look) {
        if let Some(path) = self.exact(path) {
            self.paths.push((path, look));
        }
    }

    /// A process received the reply `value` of a lookup of `path`, or the tracer sampled it, in the project `checkout`.
    fn replied(
        &mut self,
        (call, validation, later): (trace::Call, trace::Validation, bool),
        value: &[u8],
        path: &[u8],
        checkout: &[u8],
    ) {
        let project = after(path, checkout).is_some_and(|rest| matches!(rest, [] | [b'/', ..]));
        let state = fs::seen(call, value, project);
        let further = |seen: &mut Self| {
            let states = seen.varied.entry(call).or_default().entry(path.to_vec()).or_default();
            !states.iter().any(|reply| reply.state == state) && {
                states.push(fs::Reply::of(call, validation, value, project));
                true
            }
        };
        let forward = match (validation, self.metadata.entry(call).or_default().get_mut(path)) {
            (trace::Validation::After, _) => self.made.insert((call, state)),
            (trace::Validation::Before, _) => further(self),
            (_, Some(first)) => {
                let (policy, varies) = (first.observe(validation), first.state != state);
                policy | (varies && further(self))
            }
            (_, None) => {
                let replies = self.metadata.entry(call).or_default();
                replies.insert(path.to_vec(), fs::Reply::of(call, validation, value, project));
                true
            }
        };
        if forward && let Some(events) = &mut self.delegated {
            let operation = call as u8 | if later { trace::LATER } else { 0 };
            events.extend_from_slice(&[validation as u8, operation]);
            if call.directory_page() {
                let len = u32::try_from(value.len()).expect("a validated directory page fits in 64 KiB");
                events.extend_from_slice(&len.to_le_bytes());
            } else {
                events.push(u8::try_from(value.len()).expect("fixed metadata fits in 188 bytes"));
            }
            events.extend_from_slice(value);
            events.extend_from_slice(path);
            events.push(0);
        }
    }

    /// A process started `program`. Its bytes do not tell whether the host lets a run execute it, so a run that is no
    /// `compile` also keys that right (Unix). No record names a variable that the shell of a script reads. A script of the
    /// checkout is code of the project. It can use each variable of its compile, and its own path. A script of the host,
    /// such as a `clang` of the Android NDK, can use an entry of the root `[env]`. So can each program that asks for no
    /// name, below an action that gets an entry only after a question (`requests`). A program that a macro of such a
    /// compile starts can ask for a name that the root `[env]` gets later, so it counts as a list of the environment.
    /// On Windows no call of the macro shows that.
    fn started(&mut self, program: &[u8], (compile, requests): (bool, bool), checkout: &[u8]) {
        self.path(program, Look::Content);
        if requests && !names::names_variables(program) {
            self.variables.insert(TABLE.to_owned());
        }
        if requests && compile {
            self.variables.insert(String::new());
        }
        if cfg!(unix) && !compile {
            let reply = (trace::Call::Executable, trace::Validation::Repeat, false);
            self.replied(reply, &[1], program, checkout);
        } else if cfg!(unix) && script(program) {
            let project = after(program, checkout).is_some_and(|rest| rest.starts_with(b"/"));
            self.variables.insert(if project { "" } else { TABLE }.to_owned());
            if project {
                self.local(Purity::WORKSPACE.to_owned());
            }
        }
    }

    /// The result of the run serves its workspace only, for `reason`. The first reason stays.
    fn local(&mut self, reason: String) {
        self.local.get_or_insert(reason);
    }

    fn socket(&mut self, reason: String) {
        self.external_socket.get_or_insert(reason);
    }

    /// The trace lacks an observation. A draft refuses its verdict even if an earlier observation already prevented reuse.
    fn missed(&mut self, reason: String) {
        if self.impure.is_none() {
            self.impure = Some(reason.clone());
        }
        self.incomplete.get_or_insert(reason);
    }

    /// The native name whose form is the bytes `bytes` of a record. An observed set keeps each
    /// name exactly. Bytes that are no such form, which no tracer writes, make the run impure.
    fn native<'b>(&mut self, bytes: &'b [u8]) -> Option<Cow<'b, OsStr>> {
        let name = native::name(bytes);
        if name.is_none() {
            let name = String::from_utf8_lossy(bytes);
            self.missed(format!("its trace names `{name}`, which is no name of this host"));
        }
        name
    }

    /// The path that the bytes `bytes` of a record name ([`exact`]), or `None` with the run impure ([`Seen::native`]).
    fn exact(&mut self, bytes: &[u8]) -> Option<PathBuf> {
        self.native(bytes).map(|name| exact(&name))
    }

    /// The record of the start `start` does not exist. Programs without a loaded tracer library write no record.
    /// These include macOS SIP programs, set-user-ID programs, and unsupervised static programs. A
    /// fork, and the first process of the run when subrosa started a program that the tracer could not enter, are other
    /// cases. A program of the developer directory of `tracer` must write one. The `xcrun` of the host that a build
    /// script asks about the SDK of macOS leaves no gap: the key of the run holds its answer ([`Tracer::sdk`]).
    /// A program of macOS that the script of a locked package starts, such as the shell of a `configure`, leaves none
    /// either. The store seals that package. The key holds the environment, the SDK, the bytes of the program, each input
    /// that the script declares, and the state of Homebrew, whose headers and tools the shell can find. Cargo keeps the
    /// result with less.
    fn no_record(&mut self, token: &[u8], start: Option<Started>, tracer: &Tracer, scope: &Scope<'_>) {
        self.unsampled = true;
        let Some(Started {
            parent,
            dir,
            program,
            args,
            interpreter,
        }) = start
        else {
            return self.missed("its first process wrote no record".to_owned());
        };
        self.missing_child = true;
        if program.is_empty() {
            return self.missed(format!("a fork of `{parent}` ended before its record"));
        }
        let path = |name: Cow<'_, OsStr>| PathBuf::from(name.into_owned());
        let (Some(dir), Some(program)) = (self.native(&dir).map(path), self.native(&program).map(path)) else {
            return;
        };
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        let own = token.starts_with(b"p");
        let asked = tracer.sdk && program == Path::new(XCRUN) && args.get(1..).is_some_and(asks_sdk);
        let image = interpreter.as_deref().and_then(native::name);
        let image = image.as_deref().map_or(&*program, Path::new);
        let locked = tracer.sdk
            && matches!(scope, Scope::Action((_, package, _)) if tracer.skips(package, &[]))
            && ["/bin", "/sbin", "/usr/bin", "/usr/sbin", "/usr/libexec"]
                .iter()
                .any(|dir| image.starts_with(dir));
        let developer = !own
            && tracer
                .entered
                .as_deref()
                .is_some_and(|entered| program.starts_with(entered));
        if !developer && !own && (asked || locked) && matches!(scope, Scope::Action(_)) {
            self.system.insert((MACOSX, Look::Sdk));
            if !asked {
                // Homebrew changes a link there at each installation.
                let brew = ["/opt/homebrew/opt", "/usr/local/opt"];
                self.system
                    .extend(brew.map(|dir| (dir, Look::Metadata(trace::Call::Stat))));
            }
            self.untraced.push((dir, program, args));
        } else if cfg!(target_os = "macos") && matches!(scope, Scope::Action(_)) {
            self.gap(&parent, &program, interpreter.as_deref(), developer);
        } else if developer {
            self.missed(format!("`{name}` of the developer directory wrote no record"));
        } else if own
            || matches!(scope, Scope::Action(_) | Scope::Test(_))
            || program.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("git"))
        {
            self.missed(format!("`{name}` wrote no record"));
        } else {
            self.variables.insert(TABLE.to_owned());
            self.untraced.push((dir, program, args));
        }
    }

    /// A missing image hides its descendants too. Report starts, never arguments or environment values.
    fn gap(&mut self, parent: &str, program: &Path, interpreter: Option<&[u8]>, developer: bool) {
        if self.gaps.is_empty() {
            let reason = match self.impure.take() {
                Some(first) => format!("missing process records and {first}"),
                None => "missing process records".to_owned(),
            };
            self.missed(reason);
        }
        if self.gaps.len() > 8 {
            return;
        }
        let mut start = format!(
            "`{}` started `{}`",
            parent.escape_debug(),
            program.to_string_lossy().escape_debug()
        );
        if developer {
            start.push_str(" in the developer directory");
        }
        if let Some(path) = interpreter {
            start.push_str(" with interpreter `");
            start.extend(String::from_utf8_lossy(path).escape_debug());
            start.push('`');
        }
        if start.len() > 2048 || (self.gaps.len() == 8 && !self.gaps.contains(&start)) {
            self.gaps.insert("more starts omitted".to_owned());
        } else {
            self.gaps.insert(start);
        }
    }

    /// Each directory that the run made and took away, by its spellings and by its real path: nothing is there after the
    /// run, which made it at least as often as it wrote its path. It is private then, as the temporary directory of a test
    /// case is: no write in it is an effect, and no path in it is an input. A link that the run made, and `..`, can lead
    /// from there to an input, so the set is empty with one of them.
    fn gone(&self) -> FastSet<PathBuf> {
        let mut gone = FastSet::default();
        if !self.links.is_empty() || self.written.values().all(|made| *made < 0) {
            return gone;
        }
        let mut places = FastMap::<PathBuf, (i64, Vec<&PathBuf>)>::default();
        for (path, made) in &self.written {
            let place = fs::real_name(path).unwrap_or_else(|| path.clone());
            let (count, paths) = places.entry(place).or_default();
            *count += made;
            paths.push(path);
        }
        for (place, (made, paths)) in places {
            if made >= 0 && (place.symlink_metadata()).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
                gone.extend(paths.into_iter().cloned());
                gone.insert(place);
            }
        }
        let climbs = |path: &Path| {
            (path.ancestors().filter(|dir| dir.ends_with("..")))
                .any(|dir| dir.ancestors().skip(1).any(|dir| gone.contains(dir)))
        };
        let mut paths = self.paths.iter().map(|(path, _)| path).chain(self.written.keys());
        let mut names = (self.metadata.values().flat_map(FastMap::keys)).filter_map(|name| native::name(name));
        if paths.any(|path| climbs(path)) || names.any(|name| climbs(Path::new(&*name))) {
            gone.clear();
        }
        gone
    }

    /// The trace: each path once, as a name, sorted. A path that a process wrote is no input. A path that it linked is
    /// an input. An examined-only path keys its kind. Read or listed paths take those stronger observations instead.
    /// Ancestor directories of the store, the sysroot, or a prefix of `skipped` stay out, and so does each directory of
    /// [`Seen::gone`]. A build script that starts a program without a record must run again. A compiler keys existing file
    /// arguments. With [`Seen::delegated`], it also gives the events of the trace, each path absolute.
    fn finish(
        mut self,
        tracer: &Tracer,
        place: Place<'_>,
        needed: &[PathBuf],
        (skipped, served): (&[String], Option<&Path>),
        mut scope: Scope<'_>,
    ) -> (Trace, Option<Vec<u8>>) {
        let private = if matches!(scope, Scope::Test(_)) { skipped } else { &[] };
        let gone = self.gone();
        let skips = |path: &Path| {
            tracer.skips(path, private) || !gone.is_empty() && path.ancestors().any(|dir| gone.contains(dir))
        };
        self.written.retain(|path, _| !skips(path));
        for (dir, _, args) in &self.untraced {
            for arg in args {
                for file in named(dir, arg) {
                    if file.is_file() {
                        self.paths.push((file, Look::Content));
                    }
                }
            }
        }
        // Two spellings of one path agree as two opens of it do.
        let mut opens = FastMap::<PathBuf, Option<trace::Held>>::default();
        for (bytes, held) in std::mem::take(&mut self.held) {
            if let Some(path) = self.exact(&bytes) {
                let path = self::path(place.0, &name(place, &path));
                let held = opens.get(&path).map_or(held, |known| agreed(*known, held));
                opens.insert(path, held);
            }
        }
        // An open to read and to change a file can read its bytes. An empty file that kept its state from before the run up
        // to now is an input, and no process changed it. The state of a file with bytes proves less: a program can change
        // it through a memory map, and the change time stays on Windows and on a tmpfs. So the bytes of each other open
        // must be those of another write of the run.
        let mut updates = std::mem::take(&mut self.updates);
        updates.sort_by(|(one, ..), (other, ..)| one.cmp(other));
        for file in updates.chunk_by(|(one, ..), (other, ..)| one == other) {
            let (path, held, program) = &file[0];
            let Some(writes) = self.written.get(path).map(|made| made.unsigned_abs()) else {
                continue;
            };
            let now = (fs::metadata(path).ok().filter(|now| now.kind == fs::EntryKind::File)).map(|now| now.tuple);
            let kept = |held: &trace::Held| {
                held.changed < self.started
                    && now.is_some_and(|(_, index, size, _, changed, _)| {
                        size == 0 && (held.index, held.size, held.changed) == (index, size, changed)
                    })
            };
            let own = |held: &trace::Held| held.size == 0 || held.changed >= self.started && writes > 1;
            if file.iter().all(|(_, held, _)| kept(held)) {
                self.written.remove(path);
                self.paths.push((path.clone(), Look::Content));
                opens.insert(self::path(place.0, &name(place, path)), Some(*held));
            } else if !file.iter().all(|(_, held, _)| own(held)) {
                let path = name(place, path);
                self.missed(format!(
                    "`{program}` could read `{}` before it changed it",
                    path.display()
                ));
            }
        }
        if let Some((program, path)) = (self.outside.iter()).find(|(_, path)| self.written.contains_key(path)) {
            self.local = Some(format!("`{program}` wrote `{}`", name(place, path).display()));
        }
        let served = served.map(normal);
        let in_view = |path: &Path| served.as_ref().is_some_and(|dir| path.parent() == Some(dir));
        let read: FastSet<PathBuf> = (self.paths.iter())
            .filter(|(_, look)| *look != Look::Kind)
            .map(|(path, _)| normal(path))
            .collect();
        if let Some(missed) = needed.iter().find(|path| {
            if skips(path) || read.contains(&normal(path)) {
                return false;
            }
            // Clippy declares both Cargo manifests even when it disables the lint that opens them.
            // Check the declared bytes and their stability like any other compiler input.
            let manifest = |member: &Path| {
                path.file_name() == Some(OsStr::new("Cargo.toml"))
                    && path.parent().is_some_and(|dir| dir == place.0 || dir == member)
            };
            let clippy = match scope {
                Scope::Compile { clippy, .. } => clippy,
                _ => None,
            };
            if let Some((member, true)) = clippy
                && manifest(member)
            {
                self.paths.push(((*path).clone(), Look::Content));
                return false;
            }
            // rustc writes the requested workspace path into dep-info when it reads a generated Cargo file. A check of
            // Clippy that fails stops before the lints that open the declared manifests, so their served bytes count.
            let generated = path.strip_prefix(place.0).ok().and_then(|relative| {
                let name = fs::slashed(relative);
                let physical = served.as_ref()?.join(crate::view::cargo::flat(&name)?);
                let declared = read.contains(&physical) || clippy.is_some_and(|(member, _)| manifest(member));
                (declared && crate::view::cargo::logical(&physical).as_deref() == Some(&name)).then_some(physical)
            });
            match generated {
                Some(physical) if !read.contains(&physical) => self.paths.push((physical, Look::Content)),
                Some(_) => {}
                None => return true,
            }
            false
        }) {
            self.missed(format!(
                "its trace misses `{}`, which rustc read",
                name(place, &normal(missed)).display()
            ));
        }
        let (mut paths, mut found) = (BTreeSet::new(), <[FastSet<OsString>; 3]>::default());
        let compatibility = compatibility();
        let merged = |path: &[u8]| {
            let [_, database, _] = compatibility.as_ref()?;
            let name = case::strip_prefix(path, database.parent()?.to_str()?.as_bytes())?;
            Some(case::strip_prefix(name.get(r"\01DA54B25CE0D000".len()..)?, b".sysmain.sdb")?.is_empty())
        };
        let checked = |path: &Path| {
            let path = path.to_str().unwrap_or_default().as_bytes();
            (compatibility.iter().flatten())
                .any(|file| file.to_str().and_then(|file| case::strip_prefix(path, file.as_bytes())) == Some(b""))
                || merged(path) == Some(true)
        };
        for file in compatibility.iter().flatten().filter(|file| !skips(file)) {
            paths.insert((name(place, file), Look::Content));
            if let Some(events) = &mut self.delegated {
                put(events, b'R', &native::bytes(file.as_os_str()));
            }
        }
        // A tool can resolve the link to a private output directory before it opens a file.
        // Match its writes and name its inputs in that directory. Keep the observed spelling for the caller.
        let real = if scope.program() {
            fs::real(place.0).ok().filter(|root| root != place.0)
        } else {
            None
        };
        for (path, look) in std::mem::take(&mut self.paths) {
            let path = normal(&path);
            let kind = look == Look::Kind;
            if in_view(&path) {
                let entry = !kind || self.found[Found::Entry as usize].contains(&path);
                if let Some(logical) = crate::view::cargo::logical(&path).filter(|_| entry) {
                    if let Some(events) = &mut self.delegated
                        && read_for_caller(&place.0.join(&logical), &path).ok() != Some(true)
                    {
                        // The caller rejects a physical path from another view.
                        put(events, if kind { b'S' } else { b'R' }, &fs::slashed_bytes(&path));
                    }
                    paths.insert((logical.into(), Look::Served));
                } else {
                    self.missed(format!("its Cargo view does not identify `{}`", path.display()));
                }
                continue;
            }
            let private = real.as_ref().and_then(|root| {
                let relative = path.strip_prefix(root).ok()?;
                relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                    .then(|| place.0.join(relative))
            });
            let local = private.as_ref().unwrap_or(&path);
            // The root, and each directory above it, is a directory while a command runs in the root.
            if skips(&path)
                || checked(&path)
                || self.written.contains_key(local)
                || (kind
                    && (read.contains(&path) || tracer.leads_to_skipped(&path, skipped) || place.0.starts_with(&path)))
            {
                continue;
            }
            let logical = name(place, local);
            // The loader of Windows searches `PATH` for a library.
            let library =
                || look == Look::Content && path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("dll"));
            if kind || cfg!(windows) && library() {
                self.searched.extend(tracer.searched(&path));
            }
            if kind {
                for (seen, kept) in self.found.iter().zip(&mut found) {
                    if seen.contains(&path) {
                        kept.insert(logical.clone());
                    }
                }
            }
            if let Some(events) = &mut self.delegated {
                let bytes = native::bytes(path.as_os_str());
                let tags: &[u8] = match look {
                    Look::Content => b"R",
                    Look::Entries => b"L",
                    Look::Rights => b"U",
                    _ => b"SAD",
                };
                // A path whose kind a process examined takes the tag of each class that a process found.
                for (at, &tag) in tags.iter().enumerate() {
                    if !kind || self.found[at].contains(&path) {
                        put(events, tag, &bytes);
                    }
                }
            }
            if paths.insert((logical, look))
                && cfg!(windows)
                && look == Look::Content
                && scope.compiles()
                && let Ok(stored) = fs::real(&path)
                && stored != path
                && !read.contains(&stored)
                && case::strip_prefix(
                    stored.as_os_str().as_encoded_bytes(),
                    path.as_os_str().as_encoded_bytes(),
                ) == Some(b"")
            {
                // A handle can report the stored spelling when the compiler opened another spelling.
                // Keep both names. A case-sensitive directory can give each name its own file.
                let spelling = name(place, &stored);
                found[Found::Entry as usize].insert(spelling.clone());
                paths.insert((spelling, Look::Kind));
                if let Some(events) = &mut self.delegated {
                    put(events, b'S', &fs::slashed_bytes(&stored));
                }
            }
        }
        // The run made each of these directories, so nothing was at its path, and the directory above it was there.
        for dir in gone
            .iter()
            .filter(|dir| dir.parent().is_some_and(|above| !skips(above)))
        {
            for (path, state) in [(Some(dir.as_path()), Found::Absent), (dir.parent(), Found::Entry)] {
                let Some(path) = path else { continue };
                let logical = name(place, path);
                found[state as usize].insert(logical.clone());
                paths.insert((logical, Look::Kind));
                if let Some(events) = &mut self.delegated {
                    put(events, b"SAD"[state as usize], &native::bytes(path.as_os_str()));
                }
            }
        }
        // A native lookup can see an absent file which another process then creates. Preserve that drift even for
        // an uncacheable action. Each state that the run saw of a directory must be the state before the run, or one
        // that the tracer sampled after a write of the run to an entry. So no other writer hides behind that write.
        let mut moved = None;
        let written = std::cell::OnceCell::<FastSet<PathBuf>>::new();
        let mut metadata = BTreeMap::<_, FastMap<_, _>>::new();
        let outputs = place.0.join("target");
        for (call, replies) in std::mem::take(&mut self.metadata) {
            for (raw, reply) in replies {
                let Some(native) = self.native(&raw) else { continue };
                let path: Cow<'_, Path> = if cfg!(windows) {
                    Cow::Owned(exact(&native))
                } else {
                    Cow::Borrowed(Path::new(&*native))
                };
                let further = (self.varied.get(&call).and_then(|paths| paths.get(&raw))).map_or(&[][..], Vec::as_slice);
                let steady = further.iter().all(|other| other.state == reply.state);
                #[cfg(windows)]
                let from_reader = call == trace::Call::File
                    && self.projected.as_deref() == Some(raw.as_slice())
                    && reply.same_execution()
                    && steady;
                #[cfg(not(windows))]
                let from_reader = false;
                // A draft takes a listing as it takes the listing of a directory (`L`).
                if let Scope::Candidate(view, _, refused, ..) = &mut scope
                    && refused.is_none()
                    && !from_reader
                    && (call.timed() || call.attribute())
                    && let Some(saved) = view.mismatch(&path, call, reply.repeatable().filter(|_| steady))
                {
                    **refused = Some(
                        Diagnostic::error(
                            "SR5038",
                            format!(
                                "the draft cannot reproduce native file metadata for `{}`",
                                saved.display()
                            ),
                        )
                        .help("save the document and check the workspace"),
                    );
                }
                let retained = || {
                    let mut name = name(place, &path);
                    if cfg!(unix) && (raw.ends_with(b"/") || raw.ends_with(b"/.")) {
                        name.push("/.");
                    }
                    name
                };
                // A change of a reply within an entry is a change of the entry: of the directory of a query, or of the
                // file of an attribute.
                let listing = call == trace::Call::Listing;
                let within = call.within().then(|| path.parent()).flatten();
                let changed = within.unwrap_or(&path);
                // A path that the run wrote is no input, as for its bytes: a write of its own moved each field. A path
                // that the trace leaves out is none either.
                if self.written.contains_key(changed) || skips(&path) {
                    if listing || !reply.entry && !call.attribute() {
                        self.found[Found::Absent as usize].insert(changed.to_path_buf());
                    }
                    continue;
                }
                // A path of the output tree is no source: a run can wait there for a file that another action makes.
                // A program that a test runs, and a file that it finds by the ID of its unit ([`placed`]), was there
                // before the run. Its bytes are the input, because each placement gives it another identity and other
                // times. A directory query keys its entries there, as a listing (`L`) does. Its search name names no
                // program.
                if !listing {
                    if built(&outputs, changed) {
                        let runs = matches!(scope, Scope::Test(_)) && tracer.programs.contains(changed);
                        if runs || placed(changed) {
                            paths.insert((name(place, changed), Look::Content));
                        }
                        continue;
                    }
                    self.searched.extend(tracer.searched(changed));
                }
                // A writer with no sample can have made each state: a program with no record, a supervised program, an
                // event that a record misses, or a removal that Windows makes at the close of a handle. Its run agrees
                // with clean Cargo there.
                let made = |state| self.unsampled || self.made.contains(&(call, state));
                let beside = std::cell::LazyCell::new(|| match &scope {
                    Scope::Action((scripts, ..)) => wrote(scripts, changed, &tracer.budget),
                    _ => false,
                });
                let change = match reply.settle(&path, call, further, made, || *beside) {
                    Ok(_) if self.impure.is_some() => continue,
                    // Only such a writer moves a field with no event of a write, so the path is a write of the run.
                    Ok(None) => {
                        self.local(format!("a program with no record changed `{}`", retained().display()));
                        self.written.insert(path.into_owned(), -1);
                        continue;
                    }
                    Ok(Some(keyed)) => {
                        let prior = metadata.entry(call).or_default().insert(retained(), keyed);
                        if prior.is_none_or(|prior| prior == keyed) {
                            continue;
                        }
                        fs::Change::Other
                    }
                    Err(change) => change,
                };
                // The reply of an open file names its real path, and the run can write it through a link.
                let real = || self.written.keys().filter_map(|path| fs::real_name(path)).collect();
                if written.get_or_init(real).contains(changed) {
                    continue;
                }
                self.impure
                    .get_or_insert_with(|| format!("native metadata changed at `{}`", changed.display()));
                if moved.as_ref().is_none_or(|(_, previous)| change > *previous) && change >= fs::Change::Other {
                    moved = Some((within.map_or_else(retained, |entry| name(place, entry)), change));
                }
            }
        }
        if self.impure.is_none() {
            // A script or a test that reads a checkout file keys its bytes and kind. A checkout can rewrite Git HEAD
            // with the same bytes and a new identity (owner, 2026-12-05), and each worktree gives a file other times
            // (owner, 2026-12-28). Keep each reply for a file that it only examined. A proc macro also depends on file
            // times, and a test on those of a file outside its checkout.
            // The reply of an open file has its real path, which a link or a `..` in the opened path hides.
            let real = |read: &OsString| {
                let led = metadata.get(&trace::Call::Real)?.contains_key(read);
                let real = led.then(|| fs::real(&self::path(place.0, read)).ok()).flatten()?;
                Some(name(place, &real))
            };
            let read: FastSet<OsString> = match scope {
                Scope::Action(_) | Scope::Test(_) => (paths.iter())
                    .filter(|(_, look)| *look == Look::Content)
                    .flat_map(|(name, _)| [Some(name.clone()), real(name)])
                    .flatten()
                    .filter(|name| matches!(scope, Scope::Action(_)) || Path::new(name).is_relative())
                    .collect(),
                _ => FastSet::default(),
            };
            // Git records no field of a directory, and each checkout has its own. So a test keys only that it is one.
            let directory = |name: &OsString| {
                matches!(scope, Scope::Test(_))
                    && Path::new(name).is_relative()
                    && std::fs::symlink_metadata(self::path(place.0, name)).is_ok_and(|now| now.is_dir())
            };
            for (&call, observed) in &mut metadata {
                if call.timed() {
                    observed.retain(|name, _| {
                        if !read.contains(name) && !directory(name) {
                            return true;
                        }
                        found[Found::Entry as usize].insert(name.clone());
                        paths.insert((name.clone(), Look::Kind));
                        false
                    });
                }
                paths.extend(observed.keys().map(|name| (name.clone(), Look::Metadata(call))));
            }
        } else {
            metadata.clear();
        }
        if let Some(events) = &mut self.delegated {
            for program in &self.searched {
                put(events, b'Q', &native::bytes(program));
            }
            // The outer trace compares the writes of a directory with the calls that made it.
            for (path, made) in &self.written {
                let link = self.links.contains(path);
                for at in 0..(-made).max(1) {
                    let tag = if link && at == 0 { b'y' } else { b'W' };
                    put(events, tag, &native::bytes(path.as_os_str()));
                }
            }
            for path in self.linked.iter().filter(|path| !skips(path)) {
                put(events, b'K', &native::bytes(path.as_os_str()));
            }
            let named = |name: &&String| !["", TABLE].contains(&name.as_str());
            for variable in self.variables.iter().filter(named) {
                put(events, b'E', variable.as_bytes());
            }
        }
        paths.extend(self.searched.drain(..).map(|program| (program, Look::Search)));
        let bound = !self.untraced.is_empty();
        // The rule of a rename check on Windows ends each program that the tracer cannot enter.
        if let Scope::Candidate(view, _, refused, ..) = &mut scope
            && (view.document.is_some() || cfg!(windows) && view.rename.is_some())
            && refused.is_none()
            && let Some(reason) = self.incomplete.take().or_else(|| {
                self.untraced
                    .first()
                    .map(|(_, program, _)| format!("the process `{}` ran without a trace", program.display()))
            })
        {
            **refused = Some(
                Diagnostic::error("SR5038", "the private check has an incomplete trace")
                    .note(reason)
                    .help("save the document and check the workspace"),
            );
        }
        if let Some(reason) = &mut self.impure
            && !self.gaps.is_empty()
        {
            for gap in &self.gaps {
                reason.push_str(". ");
                reason.push_str(gap);
            }
            reason.push_str(
                ". macOS System Integrity Protection (SIP) can remove DYLD_INSERT_LIBRARIES and hide child processes",
            );
        }
        let external_socket = self.local.is_none() && self.external_socket.is_some();
        let purity = match (self.impure, self.local.or(self.external_socket), bound) {
            (Some(reason), Some(other), _) if matches!(scope, Scope::Test(_)) => {
                Purity::Impure(format!("{reason}. {other}"))
            }
            (Some(reason), ..) => Purity::Impure(reason),
            (None, Some(reason), _) => Purity::Local(reason),
            (None, None, true) => Purity::ToolBound,
            (None, None, false) => Purity::Tracked,
        };
        let mut written = Vec::with_capacity(self.written.len());
        let mut left: Vec<PathBuf> = self.written.keys().cloned().collect();
        while let Some(path) = left.pop() {
            if skips(&path) {
                continue;
            }
            let name = name(place, &path);
            // A build script can leave a source in the checkout or in its package, and no output directory holds it. So
            // what it left there is an input: a build takes the saved run only while the place holds the same.
            let at = Path::new(&name);
            // A generator publishes only its declared files from OUT_DIR. The files that a child build wrote
            // under target are not checkout sources. Keep the writes for invalidation and all reads of other files.
            if let Scope::Action((_, package, products)) = scope
                && (!at.is_absolute() || at.starts_with(package))
                && products.is_none_or(|out| !path.starts_with(out))
            {
                if path.is_file() {
                    paths.insert((name.clone(), Look::Content));
                } else if !path.is_symlink() && !place.0.starts_with(&path) {
                    // The run listed this directory that it wrote, or it found none there, or the directory is in such
                    // a one. So each entry is one that the run left, and an entry of another run is a change. A script
                    // that makes a directory with no such look can share it with other scripts.
                    let cleared = |path: &Path| {
                        (path.ancestors().take_while(|dir| self.written.contains_key(*dir)))
                            .any(|dir| self.found[Found::Absent as usize].contains(dir) || read.contains(dir))
                    };
                    if path.is_dir() {
                        if cleared(&path) {
                            paths.insert((name.clone(), Look::Entries));
                        }
                    } else if path.parent().is_some_and(|dir| !cleared(dir)) {
                        // The run took this entry away.
                        paths.insert((name.clone(), Look::Kind));
                    }
                    // A script can move a directory into place, and no event then names what is below it. A path that
                    // is gone has no entries.
                    for entry in std::fs::read_dir(&path).into_iter().flatten().flatten() {
                        if self.written.insert(entry.path(), -1).is_none() {
                            left.push(entry.path());
                        }
                    }
                }
            }
            written.push(name);
        }
        // A linked path that a process also wrote is no input.
        let linked = (self.linked.iter())
            .filter(|path| !skips(path) && !self.written.contains_key(*path))
            .map(|path| name(place, path))
            .collect();
        let trace = Trace {
            refused: self.refused,
            process: self.process,
            paths: paths.into_iter().collect(),
            written,
            linked,
            variables: self.variables,
            asked_by_code: self.asked_by_code,
            purity,
            source: self.source,
            clock: self.clock,
            entropy: self.entropy,
            missing_child: self.missing_child,
            external_socket,
            asked: self.asked,
            found,
            metadata,
            moved,
            unsampled: self.unsampled,
            hidden: self.unsampled && self.incomplete.is_some(),
            opens: (opens.into_iter())
                .filter_map(|(path, held)| Some((path, held?)))
                .collect(),
            system: self.system,
            cargo: self.cargo,
        };
        (trace, self.delegated)
    }
}

/// The entry of the name `name` of a reply within an entry ([`trace::Call::within`]): the name with no last part, or `.`
/// for the root.
fn entry(name: &OsStr) -> &OsStr {
    match Path::new(name).parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.as_os_str(),
        _ => OsStr::new("."),
    }
}

/// Whether `path` is in the output tree `outputs` of the workspace. A name with `..` takes the real path of its
/// directory first, since a link can come before the `..`.
fn built(outputs: &Path, path: &Path) -> bool {
    let climbs = path.components().any(|part| part == std::path::Component::ParentDir);
    match (climbs, path.parent(), path.file_name()) {
        (true, Some(dir), Some(file)) => fs::real(dir).is_ok_and(|dir| dir.join(file).starts_with(outputs)),
        _ => path.starts_with(outputs),
    }
}

/// Whether `path` is a file that a test finds by the ID of its unit in the output tree
/// ([`Exec::private`](super::action::Exec::private)).
fn placed(path: &Path) -> bool {
    path.ancestors().nth(2).is_some_and(|dir| dir.ends_with("deps"))
}

/// Paths potentially named by the bytes of program argument `arg`, relative to start directory `dir`. Considers the
/// whole argument, the bytes after `=`, and short-option values such as `-I<dir>`.
fn named(dir: &Path, arg: &[u8]) -> Vec<PathBuf> {
    let mut names = vec![arg];
    if let Some(at) = arg.iter().position(|&byte| byte == b'=') {
        names.push(&arg[at + 1..]);
    }
    if let Some(value) = arg.strip_prefix(b"-").and_then(|rest| rest.get(1..)) {
        names.push(value);
    }
    (names.into_iter())
        .filter(|name| !name.is_empty())
        .filter_map(|name| Some(dir.join(&*native::name(name)?)))
        .collect()
}

/// `path` with no `.` component and no repeated separator, in the one form of its name. On Unix `..` stays, since a
/// symlink can come before it. Windows resolves `..` by name before it opens a path, so a traced name never holds it.
/// A dep-info name then matches its traced read. On Windows an absolute path takes the form of a drive name, so each
/// form of one file gives one name: `C:\dir\f`, with its letter in upper case, or `\\server\share\f`. A record names
/// them `C:/dir/f` and `//server/share/f`, and rustc can write their verbatim forms into dep-info. A path that keeps
/// the verbatim form ([`exact`]) takes it again.
fn normal(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            #[cfg(windows)]
            Component::Prefix(prefix) => normal.push(drive(prefix.kind(), prefix.as_os_str())),
            Component::ParentDir
                if cfg!(windows) && matches!(normal.components().next_back(), Some(Component::Normal(_))) =>
            {
                normal.pop();
            }
            component => normal.push(component),
        }
    }
    #[cfg(windows)]
    if normal.is_absolute() && kept(&normal) {
        return fs::verbatim(&normal);
    }
    normal
}

/// The one form of the prefix of a Windows path ([`normal`]): `C:` for a disk and `\\server\share` for a share, also
/// from their verbatim forms `\\?\C:` and `\\?\UNC\server\share`. Each other prefix keeps its text.
#[cfg(windows)]
fn drive(kind: std::path::Prefix<'_>, text: &std::ffi::OsStr) -> OsString {
    use std::path::Prefix;
    match kind {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            OsString::from(format!("{}:", char::from(letter.to_ascii_uppercase())))
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            let mut unc = OsString::from(r"\\");
            unc.push(server);
            unc.push(r"\");
            unc.push(share);
            unc
        }
        _ => text.to_owned(),
    }
}

/// Whether a read of `path` by the Win32 rules names another file, so its name keeps the form `\\?\` ([`exact`]): its
/// last part ends with a space or a dot, or another part ends with a dot.
#[cfg(windows)]
fn kept(path: &Path) -> bool {
    let mut parts = (path.components().rev()).filter_map(|component| match component {
        std::path::Component::Normal(part) => Some(part.to_string_lossy()),
        _ => None,
    });
    let last = parts.next().unwrap_or_default();
    last.ends_with([' ', '.']) || parts.any(|part| part.ends_with('.'))
}

/// The real path of the root of a project, and the top of its checkout ([`crate::sys::fs::checkout`]). They name each
/// path of an observed set ([`name`]).
pub(super) type Place<'p> = (&'p Path, Option<&'p Path>);

/// The part of `path` that its name holds, after the count of `..` that comes before it ([`name`]).
fn held<'p>((root, top): Place<'_>, path: &'p Path) -> (usize, &'p Path) {
    if let Ok(below) = path.strip_prefix(root) {
        return (0, below);
    }
    if !top.is_some_and(|top| path.starts_with(top)) {
        return (0, path);
    }
    // The root and the path share each directory from the top down to the nearest one that holds both.
    let shared = (root.components().zip(path.components()))
        .take_while(|(of_root, of_path)| of_root == of_path)
        .count();
    let mut rest = path.components();
    rest.by_ref().take(shared).for_each(drop);
    (root.components().count() - shared, rest.as_path())
}

/// Keeps an absolute dependency fixed when another worktree reuses the result.
/// A relative dependency follows the directory that the producer used.
pub(super) fn dependency(place: Place<'_>, dir: &Path, path: &Path) -> OsString {
    if path.is_absolute() {
        normal(path).into_os_string()
    } else {
        name(place, &dir.join(path))
    }
}

/// The name of `path` in an observed set. A path below the root is relative to it, with `/`, and
/// the root itself is `.`. A path outside the root and below the top of the checkout of the root is relative to the
/// root too: `..` for each directory from the root up to the nearest one that holds the path, then the rest. So each
/// checkout of a repository names its own file, and a second checkout never checks the file of the first. Each other
/// path is absolute: a file of the machine, which each checkout shares. With no checkout, each path outside the root
/// is absolute. A trace and each relative producer dependency take their names here.
pub(super) fn name(place: Place<'_>, path: &Path) -> OsString {
    let path = normal(path);
    let (up, rest) = held(place, &path);
    if rest.is_absolute() {
        return rest.as_os_str().to_owned();
    }
    let mut name = OsString::new();
    for part in std::iter::repeat_n(OsStr::new(".."), up).chain(rest.iter()) {
        if !name.is_empty() {
            name.push("/");
        }
        name.push(part);
    }
    if name.is_empty() {
        name.push(".");
    }
    name
}

/// The path of the observed name `name` of the project whose real root is `root`: the inverse of [`name`]. The engine
/// keys a path by its bytes, so a relative name and an absolute one of one file must give the same path. Each leading
/// `..` thus removes a directory of the root, which holds no link, and `.` is the root itself. On Windows, the path has
/// the separators of a directory entry. On Unix, a final `/.` requires a directory.
pub(super) fn path(root: &Path, name: &OsStr) -> PathBuf {
    use std::path::Component;
    let name = Path::new(name);
    if name.is_absolute() {
        return name.to_path_buf();
    }
    let mut path = PathBuf::with_capacity(root.as_os_str().len() + 1 + name.as_os_str().len());
    path.push(root);
    let mut parts = name.components().peekable();
    while parts.next_if_eq(&Component::ParentDir).is_some() {
        path.pop();
    }
    path.extend(parts.filter(|part| *part != Component::CurDir));
    if cfg!(unix) && name.as_os_str().as_encoded_bytes().ends_with(b"/.") {
        path.push(".");
    }
    path
}

/// The path of a file that a process looked up or ran, from the native name of its record, in the one form of its
/// name ([`normal`]). Windows applied the Win32 rules of the call before the lookup, so the name is exact. A second
/// read by those rules removes each space and each dot at the end of the last component, and the dot at the end of
/// each other component. Such a read can find another file: `sub /` names no directory, but `sub ` reads as `sub`. On
/// Windows, such a name thus takes the form `\\?\`, which keeps each character. It is absolute, also below the root.
fn exact(name: &OsStr) -> PathBuf {
    normal(Path::new(name))
}

/// The files that the application compatibility check of Windows reads when a process starts a program that the shim
/// cache of the host lacks. CreateProcess runs the check in the process that starts the program, and the loader can
/// map `apphelp.dll` into the program that starts. A record holds these reads only on a miss of the cache, which is
/// state of the host. So each observed set holds the files, in this spelling, and a change of the database keys each
/// run again (lead, 2026-12-24). A record that spells them otherwise names the same files: the rule of `case` compares
/// them. Windows merges the two databases into `AppPatch\<stamp>.sysmain.sdb`, and a miss then reads that file. No set
/// holds it, because each one holds its parts. `None` on another host, and with no `SystemRoot`.
fn compatibility() -> Option<[PathBuf; 3]> {
    let root = std::env::var_os("SystemRoot").filter(|_| cfg!(windows))?;
    let root = Path::new(&root);
    Some(
        [
            r"System32\apphelp.dll",
            r"AppPatch\sysmain.sdb",
            r"AppPatch\MergeSdbFilesSource\sysMerge.sdb",
        ]
        .map(|file| normal(&root.join(file))),
    )
}

/// Each variable that names the temporary directory, with the directory `dir`.
pub(super) fn temporaries(dir: &Path) -> impl Iterator<Item = (OsString, OsString)> {
    TEMPORARY
        .map(|name| (name.into(), dir.as_os_str().to_owned()))
        .into_iter()
}

/// Whether the variable `name` names the temporary directory, which each traced run gets of its own, or on macOS the
/// cache of `xcrun` ([`XCRUN_DB`]).
pub(super) fn temporary(name: &str) -> bool {
    TEMPORARY
        .iter()
        .any(|temporary| *temporary == name || (cfg!(windows) && temporary.eq_ignore_ascii_case(name)))
        || cfg!(target_os = "macos") && name == XCRUN_DB
}

/// Whether a trace keys the value of the variable `name`, when a process read it. It keys no variable of the temporary
/// directory, the key of the entropy of a test run, the admission root of a nested subrosa, or `PATH`, whose searches
/// key their resolution instead.
pub(super) fn keyed(name: &str) -> bool {
    #[cfg(windows)]
    if [
        super::link::MSVC_LINKER,
        super::link::MSVC_MACRO,
        super::link::MSVC_OUT,
        super::link::MSVC_STORE,
        crate::sys::process::PDB_ENDPOINT,
    ]
    .iter()
    .any(|private| private.eq_ignore_ascii_case(name))
    {
        return false;
    }
    #[cfg(target_os = "macos")]
    if [
        super::link::MAC_LINKER,
        super::link::MAC_OUT,
        super::link::MAC_RELATIVE_OUT,
        super::link::MAC_ARGUMENTS,
    ]
    .contains(&name)
    {
        return false;
    }
    let private = |variable: &str| name == variable || cfg!(windows) && variable.eq_ignore_ascii_case(name);
    !temporary(name) && !is_path(name) && !private(crate::sys::rt::ADMISSION_ROOT)
}

fn is_path(name: &str) -> bool {
    name == "PATH" || (cfg!(windows) && name.eq_ignore_ascii_case("PATH"))
}

#[cfg(test)]
mod tests;
