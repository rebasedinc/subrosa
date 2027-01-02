//! One action: its invocation and key, an earlier result of its key, its process, and the publication
//! of its run. Keying and observation read the engine. The rest owns its data, so the scheduler polls it while the
//! engine lane takes another step.

use std::{
    cell::{Cell, LazyCell, RefCell},
    collections::{BTreeMap, BTreeSet, hash_map::Entry},
    ffi::{OsStr, OsString},
    future::{Future, poll_fn},
    path::{Path, PathBuf},
    sync::Arc,
    task::{Poll, Waker},
};

use super::{
    BUILD_FACTS, CARGO_REPORT, Done, HOST, TOOLCHAIN_CARGO, run,
    schedule::{Runs, Unpublished},
    store_error, trace,
};
use crate::{
    diagnostic::Diagnostic,
    digest::{self, B3, Domain, Encoder},
    engine::{
        Cx, Failure, Mark, Moment, Query,
        inputs::{
            Digest, DirEntries, Drift, EnvOs, NativeBatch, NativeMetadata, PathKind, Queried, Rights, Tree, Writes,
            Written, kind_value,
        },
    },
    evidence::collected::Collected,
    format::{
        admission::Work,
        depinfo,
        events::Why,
        native,
        rustc::{Message, Reported, message},
        state::{Decoder, Persist, Writer},
    },
    model::{
        BitSet, Id, Interner, Names,
        hash::{FastMap, FastSet},
    },
    plan::{Artifact, Input, Unit, Units},
    project::{CrateKind, Root},
    store::{self, Look, Observed, Operation, PathSet, Purity, Recorded, Sealed, Slot, Store},
    sys::{
        fs::{self, At, EntryKind, slashed},
        process::{self, ProcessResult, ProcessSpec},
        rt::{self, Budget, Listing, Token, Tokens},
    },
    toolchain::{
        Arg, Found, Lowering, Mode, Sink, Symbol, Xcode,
        lower::{SlotPlan, artifact_variables},
    },
    view,
};

/// The longest command line of a compile on Unix, in bytes: Linux takes at most 128 KiB in one argument.
const LINE: usize = 128 * 1024;

/// What a computation of `Built` knows of the plan and the machine, and the result of each action so far.
pub(super) struct Exec<'p> {
    pub(super) units: &'p Units,
    /// The root executable whose cached bytes must verify before any repair or launch.
    pub(super) tool: Option<usize>,
    pub(super) team: Option<super::team::Policy>,
    /// Rust dynamic libraries in this plan, in stable unit ID order.
    pub(super) dylibs: Vec<Id<Unit>>,
    pub(super) lowering: &'p Lowering,
    pub(super) dependencies: crate::plan::Dependencies,
    pub(super) names: Arc<Names>,
    pub(super) store: Store,
    pub(super) result_index: Arc<store::ResultIndex>,
    /// The real path of the project root: the working directory of each action.
    pub(super) root: PathBuf,
    /// The root of the project, which keys its facts.
    pub(super) project: Root,
    /// The saved root when this execution builds a candidate in a private copy.
    pub(super) candidate: Option<Arc<crate::engine::inputs::Candidate>>,
    /// subrosa itself: the `$CARGO` of build-time code.
    pub(super) sr: PathBuf,
    /// Shared workspace declarations when the resolved view is unavailable.
    pub(super) workspace_view: Option<Arc<ScriptView>>,
    /// Whether the reports of the operation hold the facts of the project.
    pub(super) facts: bool,
    /// The directory of the Cargo files that subrosa serves to a traced run, once it holds them.
    pub(super) served: Option<PathBuf>,
    /// The directory of the final artifacts of the request.
    pub(super) target: PathBuf,
    /// Each compiler of the plan, in the order of `Lowering::compilers`.
    pub(super) compilers: Vec<Compiler>,
    /// Whether this rustdoc can write and combine per-crate index metadata.
    pub(super) doc_parts: bool,
    /// Whether the stable compiler writes symbol-ordered rows in a Stringdex search index.
    pub(super) native_doc_index: bool,
    /// The target of the bundle that it runs, when this host is of another one.
    pub(super) foreign: Option<String>,
    /// The tools of Xcode on a macOS host, with the SDK of `SDKROOT` when the user names one.
    pub(super) xcode: Option<Xcode>,
    /// Only the first test harness with the default Mac linker starts reads for the link.
    pub(super) reading_linker: Cell<bool>,
    /// Whether a user variable read by a build script names each tool kind: `CC`, `CXX`, or `AR`. subrosa supplies no tool
    /// of a named kind.
    pub(super) named: [bool; 3],
    /// The number of jobs that a build script can run: the tokens of the root.
    pub(super) jobs: usize,
    /// The variables of the host that start the tools of an action ([`super::HOST`]).
    pub(super) host: Vec<(OsString, OsString)>,
    /// The root `[env]`, each path absolute. A compile keys an entry only where it reads it. The run of a build script
    /// keys each one ([`Exec::supplied`]).
    pub(super) entries: Vec<(OsString, OsString)>,
    /// Each variable of the root `[env]` that holds the commit of `HEAD`, unset for a checkout with no commit. Only a
    /// compile gets it, and keys it where it reads it. So a commit runs no build script and no test again.
    pub(super) revisions: Vec<(String, Value)>,
    /// The runner of each target whose `[target]` entry names one.
    pub(super) runners: Vec<super::runner::Runner>,
    pub(super) done: Vec<Option<Done>>,
    /// Whether the command can do without the file of a test program whose cases each have a pass to reuse.
    pub(super) sparing: bool,
    /// Each test program that a sweep of a CI store removed, by its unit: the digest of its content, or `None` once a
    /// case needs it ([`Exec::removed`]).
    pub(super) spared: FastMap<usize, Option<B3>>,
    /// Each run unit of the plan, when the operation runs tests.
    pub(super) tests: Vec<super::runner::RunUnit>,
    /// What the scheduler reads of each run unit of `tests`, in their order, or of `bundled`.
    pub(super) scheduled: Vec<super::runner::Scheduled>,
    /// The run units of a bundle, in place of those of the plan.
    pub(super) bundled: Vec<(
        (super::runner::Harness, crate::project::CrateKind),
        crate::format::bundle::RunUnit,
    )>,
    /// The corpus of each fuzz crate of `tests`, by its unit, as `runner::corpora` gives it.
    pub(super) corpora: FastMap<usize, (bool, Result<Vec<String>, String>)>,
    /// Whether the build ended and `target/` holds its final files: this run of the scheduler follows the build.
    pub(super) built: bool,
    /// The metadata of each running library that released the actions that need only it.
    pub(super) released: Vec<Option<Released>>,
    /// Each test that takes its own library as metadata, with the library and its direct alias.
    pub(super) test_metadata: FastMap<usize, (usize, String)>,
    /// The provisional producers whose metadata can still change. Their consumers defer diagnostics and publication.
    /// Each action has one while a worker can take the build ([`Exec::saved_scripts`]).
    pub(super) speculative: Vec<u32>,
    /// Diagnostics that depend on a provisional producer, on a pending decision to reuse documentation, or on a compile
    /// that can start again ([`Exec::shares_out_dir`]).
    pub(super) deferred: RefCell<FastMap<usize, Vec<super::Deferred>>>,
    /// Each library's closure digest for library consumers and metadata consumers. Available once each library in its
    /// closure has a result.
    pub(super) closures: RefCell<Vec<[Option<B3>; 2]>>,
    /// The size of each library's file and of its metadata in the store, once it has a result ([`Exec::mapped`]).
    pub(super) sizes: RefCell<Vec<[Option<u64>; 2]>>,
    /// A prior archive can test an existing program. A compiler must never read it on this path.
    pub(super) probe: Option<(usize, B3)>,
    /// The program needs a compiler. Repeat the lookup with a verified library.
    pub(super) refresh: bool,
    /// The invocation and observed digests of the previous result of each unit, by whether the action runs its build
    /// script, for the reason of a rebuild.
    pub(super) before: FastMap<(B3, bool), (B3, B3)>,
    pub(super) places: FastMap<u64, (B3, B3)>,
    /// The store operation of the command, which the write of the tracer shares.
    pub(super) shared: Arc<super::Shared>,
    /// Whether this run ends its operation: no command lent one.
    pub(super) ends: bool,
    /// The workspace ID of the root, which names its incremental slots.
    pub(super) workspace: Arc<str>,
    /// Test processes run beside the resolved manifest, which a link can place outside the named project directory.
    pub(super) test_workspace: std::cell::OnceCell<Arc<str>>,
    /// The processor capabilities and available parallelism for this test operation.
    pub(super) test_cpu: std::cell::OnceCell<Option<B3>>,
    /// The operation, from the first write to the store.
    pub(super) operation: Option<Arc<Operation>>,
    /// Each file that the operation wrote, for its flush.
    pub(super) written: Vec<PathBuf>,
    /// The history note of each `ui` crate that this run read, by its key, so that each note reads once.
    pub(super) notes: Arc<super::runner::Notes>,
    /// The places of each group of the root `[test]` that sets `threads`.
    pub(super) group_places: Arc<super::runner::Places>,
    pub(super) room: Arc<super::runner::Room>,
    /// Each action whose input changed while it ran, with the path of that input, and whether another writer can have
    /// moved it: the input moved ([`Cx::changed`]), and the run hid no write.
    pub(super) drift: Vec<(usize, PathBuf, bool)>,
    /// The top of the checkout of the root ([`Exec::checkout`]), once a run of the build named a path.
    pub(super) checkout: std::cell::OnceCell<Option<PathBuf>>,
    /// The directories beside its own that each action may write, then the entries of the root that an action of a unit
    /// of the workspace may write ([`Exec::writes`]), once one starts.
    pub(super) writable: std::cell::OnceCell<(Vec<PathBuf>, Vec<PathBuf>)>,
    /// Whether an action that takes a write rule started on a host whose kernel keeps none (SR5078).
    pub(super) unruled: Cell<bool>,
    /// The variables of the shell that each action gets at its start ([`Exec::declared`]).
    pub(super) wanted: RefCell<FastMap<usize, BTreeSet<String>>>,
    /// What the run of each build script writes below a directory of the shell ([`Exec::homeless`]).
    pub(super) homes: RefCell<FastMap<usize, super::home::Homes>>,
    /// The microseconds that the runs of each build script took in this build ([`Exec::lacked`]).
    pub(super) spent: FastMap<usize, u64>,
    /// Each package whose code asked for a credential of the shell in this build, with that name (SR5086).
    pub(super) withheld: RefCell<BTreeSet<(String, String)>>,
    /// Each script that asked `$CARGO` for sources which only the complete metadata holds.
    pub(super) complete: RefCell<FastSet<usize>>,
    pub(super) tracer: trace::Tracing,
    /// Why the earlier result of each unit was not tracked, by whether the action runs its build script.
    pub(super) impure: FastMap<(B3, bool), String>,
    /// Each action that runs a second time beside its saved result, which `done` holds.
    pub(super) again: FastMap<usize, super::verify::Again>,
    /// The prefix of the records of each build script of the workspace that the build started ([`trace::Scope::Action`]).
    pub(super) scripts: RefCell<Vec<PathBuf>>,
    /// Each compile and each doc step whose proc macro writes into `OUT_DIR`. It runs on its own copy of that
    /// directory, because each other action reads the one that the build script left.
    pub(super) own: FastSet<usize>,
    /// The Cargo identity of the unit of each action that gave a diagnostic, by the action.
    pub(super) identities: RefCell<FastMap<usize, Arc<super::Named>>>,
    /// The sources of each running action for JSON records, from the digests that keying took from the newest path set.
    pub(super) bases: FastMap<usize, super::Sources>,
    /// The compiles whose record holds the errors of their source, and not an output.
    pub(super) rejected: FastSet<usize>,
    /// The diagnostics of each compile of a compile-fail case that has a result in this build, which its run unit
    /// compares.
    pub(super) cases: FastMap<usize, Vec<Reported>>,
    /// The doc request of the build while it runs, with the claim of its doc directory.
    pub(super) docs: Option<super::doc::Docs>,
}

/// A compiler of the plan on this host.
#[derive(Default)]
pub(super) struct Compiler {
    pub(super) rustc: PathBuf,
    /// Its sysroot, whose identity keys each file in it.
    pub(super) sysroot: PathBuf,
    /// The sysroot that rustup installed, when `sysroot` is a view of it: a compiler opens each linked file by its real
    /// path. Else `sysroot`.
    pub(super) base: PathBuf,
    /// The installed source directories as Rust names them in debug information.
    library_maps: Vec<OsString>,
    /// Its host: that of rustc, of rustdoc, and of each build script, which the tracer must serve.
    pub(super) host: String,
    /// Whether it is a nightly: a build script that sets `RUSTC_BOOTSTRAP` then gets a warning, not an error, as in
    /// Cargo.
    pub(super) nightly: bool,
    /// The fact collector that each check of a member loads, for the key in the plan (`lower::Compiler::collector`).
    pub(super) collector: Option<PathBuf>,
}

impl Compiler {
    /// The compiler of `toolchain`, with its `rustc` and its sysroot.
    pub(super) fn of(toolchain: &crate::toolchain::Toolchain, (rustc, sysroot): (PathBuf, PathBuf)) -> Self {
        let prefix = super::library::prefix(toolchain);
        let roots = std::iter::once(&sysroot).chain((sysroot != toolchain.sysroot).then_some(&toolchain.sysroot));
        let library_maps = roots
            .map(|root| {
                let mut map = OsString::from("--remap-path-prefix=");
                map.push(root.join(crate::toolchain::library_dir()));
                map.push("=");
                map.push(&prefix);
                map
            })
            .collect();
        Self {
            rustc,
            sysroot,
            library_maps,
            base: toolchain.sysroot.clone(),
            host: toolchain.host.clone(),
            nightly: toolchain.nightly(),
            ..Self::default()
        }
    }

    /// The `bin` directory of its sysroot, which holds its tools.
    pub(super) fn tools(&self) -> PathBuf {
        self.sysroot.join("bin")
    }

    pub(super) fn tool(&self, name: &str) -> PathBuf {
        self.tools().join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    /// The directory of its standard library for `triple`.
    fn libraries(&self, triple: &str) -> PathBuf {
        self.sysroot.join("lib/rustlib").join(triple).join("lib")
    }
}

/// The exact value of a variable that an action gets, or `None` when it is unset.
pub(super) type Value = Option<OsString>;

/// The digest that an observed set holds for the value `value`.
pub(super) fn keyed(value: &Value) -> Option<B3> {
    value.as_deref().map(store::variable)
}

/// The digest now of the path `name` below `root`, which a run observed as `look`: its content, its
/// tree, its entries, its kind, its rights, the program that a search of `PATH` finds, the SDK that `xcrun` finds, or
/// the answer of subrosa to the project.
pub(super) async fn observed_digest(
    cx: &mut Cx<'_>,
    (root, project): (&Path, &Root),
    name: &OsStr,
    look: Look,
    trace: Option<&trace::Trace>,
) -> Result<Option<B3>, Failure> {
    let path = trace::path(root, name);
    Ok(match look {
        Look::Content | Look::Loader => *cx.get::<Digest>(&path).await?,
        Look::Tree => *cx.get::<Tree>(&(path, true)).await?,
        Look::Entries => (*cx.get::<DirEntries>(&path).await?).as_ref().map(|entries| {
            super::reuse::listing(entries.into_iter().map(|entry| (native::bytes(entry.name), entry.kind)))
        }),
        Look::Kind => (*cx.get::<PathKind>(&path).await?).map(|kind| B3::of(&kind.to_le_bytes())),
        Look::Rights => *cx.get::<Rights>(&path).await?,
        Look::Metadata(crate::format::trace::Call::Listing) => *cx.get::<Queried>(&path).await?,
        Look::Metadata(call) => {
            NativeMetadata::observed(
                cx,
                (path, call),
                trace.and_then(|trace| trace.metadata(name, call)).map(Some),
            )
            .await?
        }
        Look::Search => {
            let path = cx.get::<EnvOs>(&"PATH".to_owned()).await?;
            let mut found = Vec::new();
            for dir in std::env::split_paths(path.as_deref().unwrap_or_default()).filter(|dir| dir.is_absolute()) {
                let file = dir.join(name);
                if *cx.get::<PathKind>(&file).await? == Some(kind_value(EntryKind::File)) {
                    let right =
                        NativeMetadata::observed(cx, (file.clone(), crate::format::trace::Call::Executable), None)
                            .await?;
                    if meets(&mut found, &file, right) {
                        break;
                    }
                }
            }
            (!found.is_empty()).then(|| B3::of(&found))
        }
        Look::Sdk => crate::toolchain::sdk_answer(cx, name).await?,
        // subrosa names each answer and each served file with its own text.
        Look::Answer | Look::Served => {
            *cx.get::<view::Answer>(&(project.clone(), look, name.to_string_lossy().into_owned()))
                .await?
        }
    })
}

/// Adds `file`, which a search of `PATH` meets, to the answer `found` of the search. `right` is the answer of the host
/// to `Call::Executable`. Gives whether the search ends there: it passes over a file that the host lets no process run.
pub(super) fn meets(found: &mut Vec<u8>, file: &Path, right: Option<B3>) -> bool {
    let runs = crate::sys::fs::runs(right);
    found.extend_from_slice(&native::bytes(file.as_os_str()));
    found.push(u8::from(runs));
    runs
}

/// Reads the current value of each observed path in record order. The caller adds its environment.
pub(super) async fn observed_paths(
    cx: &mut Cx<'_>,
    (real, root): (&Path, &Root),
    set: &PathSet,
) -> Result<Observed, Failure> {
    let mut paths = Vec::with_capacity(set.paths.len());
    for chunk in set.paths.chunks(rt::STAT_INPUT_BATCH) {
        cx.stat_observed(chunk, |name| trace::path(real, name)).await;
        let lookups = chunk.iter().enumerate().filter_map(|(at, (name, look))| match look {
            Look::Metadata(call) if *call != crate::format::trace::Call::Listing => {
                Some((at, (trace::path(real, name), *call)))
            }
            _ => None,
        });
        let mut batch = NativeBatch::read(cx, lookups).await;
        for (at, (name, look)) in chunk.iter().enumerate() {
            let value = match batch.as_mut().and_then(|batch| batch.take(at)) {
                Some((key, reply)) => NativeMetadata::observed(cx, key, Some(reply)).await?,
                None => observed_digest(cx, (real, root), name, *look, None).await?,
            };
            paths.push((name.clone(), *look, value));
        }
    }
    Ok(Observed { paths, env: Vec::new() })
}

/// Why an action has no result: coded errors, or none when rustc reported its errors itself.
pub(super) type Failed = Vec<Diagnostic>;

/// Whether a result lookup can repair records and replay diagnostics.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Build,
    Cached,
    Read,
}

/// How the invocation identifies the library files.
enum Files<'a> {
    /// Key each direct library and the closure of its dependencies.
    Current,
    /// Reconstruct the private invocation from the saved plan and its current libraries.
    Proposed,
    /// Record each file separately for the result of a run.
    Consumed(&'a RefCell<Vec<(u32, B3)>>),
    /// Keep each argument and file name. Omit file digests only for the context of a possible independent lookup.
    Names,
}

/// Changes since the last compile of a plain library, including any edits that reuse skipped.
pub(super) enum LibraryChange {
    Required(u32),
    Unused(Vec<String>),
}

/// A validated earlier result and the record that binds it.
pub(super) struct Reused {
    pub(super) done: Done,
    pub(super) key: B3,
    pub(super) tree: B3,
}

/// The observed sets and the next output name of an action whose key has no result.
#[derive(Debug)]
pub(super) struct Keyed {
    pub(super) invocation: B3,
    pub(super) prediction: B3,
    pub(super) sets: Vec<PathSet>,
    pub(super) checked: Vec<Observed>,
}

/// The metadata of a running library: its output directory, and the name and
/// digest of its `.rmeta` file. A consumer reads it in place before the library publishes.
#[derive(Debug)]
pub(super) struct Released {
    pub(super) dir: String,
    pub(super) name: String,
    pub(super) digest: B3,
}

/// A cacheable invocation's native claim and metadata publisher.
pub(super) type InvocationClaim = rt::Claim<store::claim::Acquired>;

/// The next step on a cache miss, before or after taking the publication lock.
pub(super) enum Pending {
    Claim(B3),
    Run(Box<Miss>, Why),
}

/// An action that must run: its invocation, its new output directory, and the digests that its key consumed.
#[derive(Debug)]
pub(super) struct Miss {
    pub(super) team: Option<Box<super::team::Build>>,
    pub(super) invocation: B3,
    /// The claim, held through publication: of the invocation, or of the prediction of an incremental compile.
    pub(super) claim: Option<InvocationClaim>,
    /// What the run of a build script left ([`Exec::trace`]).
    pub(super) left: Writes,
    /// When its process started.
    pub(super) started: Moment,
    pub(super) dir: String,
    pub(super) consumed: Vec<B3>,
    /// Each output directory of a producer that its record names ([`Recorded::runs`]).
    pub(super) runs: Vec<String>,
    pub(super) operation: Arc<Operation>,
    /// The invocation as text, for its invocation record.
    pub(super) lines: Vec<String>,
    /// The variables of the shell that its process gets ([`Exec::declared`]), each with its exact value.
    pub(super) declared: Vec<(String, OsString)>,
    /// Declared dependency inputs before the script started. Observation adds the script's other reads.
    pub(super) source_files: Vec<(OsString, Look, Option<B3>)>,
    /// The variables of the shell and of the root `[env]` that the run of a build script does not get ([`Exec::lacked`]).
    pub(super) lacked: Vec<String>,
    /// The declarations for Clippy or the complete graph for a script that requested sources.
    pub(super) metadata: Option<Arc<ScriptView>>,
    /// The stamp of the private copy of its package in its output directory that the run of a build script of a package
    /// of the store goes on ([`crate::sys::fs::stamp`]).
    pub(super) copy: Option<B3>,
    /// The place of the incremental slot of a compile, and what the plan decides for it.
    pub(super) place: Option<(PathBuf, SlotPlan, store::SlotStart)>,
    /// The incremental slot of a compile. Its process also holds it until native cleanup ends.
    pub(super) slot: Option<Arc<Slot>>,
    /// The workspace-relative output link that the compiler receives. Its kind is no input of the action.
    pub(super) relative_out: Option<PathBuf>,
    /// The prefix of the records of the trace of its run.
    pub(super) trace: Option<PathBuf>,
    /// The notes of the compilers of this run of a build script, and their place when it ends well (`programs.rs`).
    pub(super) programs: Option<[PathBuf; 2]>,
    /// The write rule of the run of a build script of a dependency: what it may write, and what the rule keeps
    /// ([`refused`]).
    pub(super) rule: (Vec<PathBuf>, Vec<PathBuf>),
    /// Both the editor and the compiler trace must verify the same protected read.
    #[cfg(windows)]
    pub(super) draft: Option<Arc<process::DraftSource>>,
    /// The workspace ID of the root, which the key of a local result holds.
    pub(super) workspace: Arc<str>,
    /// The path sets of the invocation record, newest first, which keying read: the run adds its own set to them.
    pub(super) sets: Vec<PathSet>,
    /// Whether the run only proves that its unit links ([`Lowering::proves`]): it writes into [`PROOF`] of its output
    /// directory, which goes before the seal.
    pub(super) proof: bool,
}

#[derive(Debug)]
pub(super) struct ScriptView {
    pub(super) reports: PathBuf,
    served: PathBuf,
}

/// The directory of the output directory where a link that only proves that it links writes ([`Symbol::Proof`]).
const PROOF: &str = "proof";

/// The directory of the output directory of a compile that holds its own copy of `OUT_DIR` ([`Exec::own`]), at the
/// depth of the first one. The name of an artifact holds no such extension.
const OWN: &str = "out.own";

/// What the run of an action left: what its process gave, and the token of the action, which pays for its publication
/// too.
#[derive(Debug)]
pub(super) struct Ran {
    pub(super) ended: Result<ProcessResult, Diagnostic>,
    pub(super) token: Token,
    /// Each path outside the write rule whose write the kernel refused ([`refused`]), when the process failed under the
    /// rule, or when it can write into the `OUT_DIR` of its build script.
    pub(super) refused: Vec<PathBuf>,
    /// Each variable that the code of the failed action asked for and that its environment lacked, with whether only late
    /// code asked ([`trace::Trace::asked_by_code`]).
    pub(super) missing: Vec<(String, bool)>,
}

/// Each message of rustc that the running processes gave, with its action, in order.
pub(super) type Heard = RefCell<Vec<(usize, Message)>>;

/// The stop of one action's process. The scheduler sets it when a producer fails.
/// One task waits for it, on the scheduler's thread.
#[derive(Default)]
pub(super) struct Stop {
    set: Cell<bool>,
    waker: Cell<Option<Waker>>,
}

impl Stop {
    /// Resets the stop after every task of the old attempt ends.
    pub(super) fn reset(&self) {
        self.set.set(false);
        drop(self.waker.take());
    }

    /// Stops the process and wakes its task.
    pub(super) fn set(&self) {
        self.set.set(true);
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    /// Ends when the stop is set. A pending poll keeps the latest waker.
    pub(super) fn wait(&self) -> impl Future<Output = ()> + '_ {
        poll_fn(|cx| {
            if self.set.get() {
                return Poll::Ready(());
            }
            let kept = self.waker.take().filter(|waker| waker.will_wake(cx.waker()));
            self.waker.set(Some(kept.unwrap_or_else(|| cx.waker().clone())));
            Poll::Pending
        })
    }
}

/// What a run observed: its inputs, its purity, a path that changed while it ran, and what the open of each read gave.
pub(super) type Seen = (Observed, Purity, (Option<PathBuf>, trace::Opens));

/// A run before its records. Holds its observations, reports, and
/// output-directory seal when available.
#[derive(Debug)]
pub(super) struct Publication {
    pub(super) miss: Miss,
    pub(super) observed: Observed,
    artifacts: Vec<PathBuf>,
    pub(super) diagnostics: Vec<Reported>,
    /// What a run of a build script discovered. Its tree is its one artifact, with an empty name.
    pub(super) found: Option<Found>,
    /// The microseconds that its process ran, and those before the metadata of its compile was ready.
    duration: u64,
    front: u64,
    /// Whether its inputs held while it ran. Only then, and only for a run that is not impure, does
    /// its key get a result record.
    pub(super) verified: bool,
    pub(super) purity: Purity,
    /// The name and digest of its `.rmeta` file, which its release hashed.
    released: Option<(String, B3)>,
    /// The action key of a final link, which names each of its files of more than one leaf.
    named: Option<B3>,
    /// Whether a path in `target/` can share a file that it links ([`Exec::shares`]).
    shares: bool,
    sealed: Option<Sealed>,
}

/// How far a publication went: to the seal of its output directory, or to its records.
#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "each run moves one stage once")]
pub(super) enum Stage {
    Sealed(Box<Publication>),
    /// The result stored for the key, the run's tree, and its written files. Also holds the sealed output listing
    /// when the result is its own. Keep the claim until the scheduler removes the directory from
    /// unpublished output. Otherwise cancellation can delete a result that a reader just acquired.
    /// The last field is the compiler state to save, which no consumer waits for.
    Recorded(
        Recorded,
        B3,
        Vec<PathBuf>,
        Option<Listing>,
        Option<InvocationClaim>,
        Option<(Arc<Operation>, Arc<Slot>)>,
        B3,
    ),
}

/// Programs can use this result only after the full invocation and observed inputs match.
pub(super) fn retained_library(invocation: &B3) -> B3 {
    let mut key = Encoder::new(Domain::Fingerprint);
    key.str("retained library");
    key.digest(invocation);
    key.finish()
}

/// Clippy names the configuration by its absolute path. Observation and replay use the same name
/// below the root so each worktree checks and reports its own file.
fn clippy_config(diagnostic: &Reported, root: &Path) -> Option<(String, PathBuf)> {
    let span = diagnostic.primary()?;
    let file = crate::sys::fs::plain(PathBuf::from(&span.file));
    if file.ends_with("clippy.toml") || file.ends_with(".clippy.toml") {
        Some((span.file, file.strip_prefix(root).ok()?.to_owned()))
    } else {
        None
    }
}

impl Publication {
    pub(super) fn new(
        miss: Miss,
        (observed, purity): (Observed, Purity),
        (artifacts, diagnostics, (duration, front)): (Vec<PathBuf>, Vec<Reported>, (u64, u64)),
        found: Option<Found>,
        (verified, released, named, shares): (bool, Option<(String, B3)>, Option<B3>, bool),
    ) -> Box<Self> {
        Box::new(Self {
            miss,
            observed,
            artifacts,
            diagnostics,
            found,
            duration,
            front,
            verified,
            purity,
            released,
            named,
            shares,
            sealed: None,
        })
    }

    /// Removes the files of the output directory that no result holds. The dep-info file names the directory, so a
    /// library builds the same tree in each directory without it. A link that proves that it links keeps no binary.
    pub(super) fn strip(&self, store: &Store) -> std::io::Result<()> {
        if let Some(depinfo) = (self.artifacts.iter()).find(|path| path.extension() == Some(OsStr::new("d"))) {
            std::fs::remove_file(depinfo)?;
        }
        match self.miss.proof {
            true => std::fs::remove_dir_all(store.path(&self.miss.dir).join(PROOF)),
            false => Ok(()),
        }
    }

    /// Seals the output directory (steps 4 and 5) with the spare tokens of `tokens`: each file becomes read-only. A
    /// file with another name, which a later write can reach through that name, gets a file of its own.
    fn seal(&self, store: &Store, admission: (&Tokens, &Budget)) -> std::io::Result<Sealed> {
        self.strip(store)?;
        let known = (self.released.as_ref(), self.named.as_ref());
        self.miss.operation.seal(
            store,
            &self.miss.dir,
            admission,
            known,
            (self.found.is_some(), self.miss.slot.as_deref()),
        )
    }

    /// Creates the result and invocation records of the run, whose directory is `sealed` (step 6). The record that
    /// the key has wins. A local result takes the key of its workspace. An impure run or a run with changed inputs
    /// creates no result record. Its own result supplies the key's result.
    fn record(self: Box<Self>, store: &Store, sealed: Sealed) -> std::io::Result<Stage> {
        let Self {
            mut miss,
            observed,
            artifacts,
            diagnostics,
            found,
            duration,
            front,
            verified,
            purity,
            shares,
            ..
        } = *self;
        let dir = miss.dir.clone();
        let operation = &miss.operation;
        // Whether an artifact of the run has the name `file`.
        let named = |file: &str| {
            (artifacts.iter()).any(|path| path.file_name().is_some_and(|name| name.to_string_lossy() == file))
        };
        let artifacts: Vec<(String, B3)> = match found {
            Some(_) => vec![(String::new(), sealed.tree)],
            None => (sealed.files.into_iter()).filter(|(file, _)| named(file)).collect(),
        };
        // A retained work product can describe earlier source bytes. Never serve it to a new compiler.
        if let Some(slot) = &miss.slot
            && !slot.metadata.is_empty()
            && !artifacts
                .iter()
                .any(|(name, digest)| name.ends_with(".rmeta") && !slot.metadata.contains(digest))
        {
            miss.invocation = retained_library(&miss.invocation);
        }
        // A final path can share a linked artifact or a companion file. Its stat identifies a later write through that path.
        let out = store.path(&dir);
        let shared = (artifacts.iter().filter(|_| shares))
            .flat_map(|(main, _)| super::materialize::beside(main))
            .filter_map(|(name, _)| {
                let sealed = crate::sys::fs::seal(&out.join(&name)).ok()?;
                Some((name, sealed))
            })
            .collect();
        let mut written = sealed.written;
        // The run of a build script takes the one directory of its tree, and its own directory goes. A run that names
        // its own directory keeps it.
        let first = match &found {
            Some(found) if !names(found, &diagnostics, &dir) => {
                let (first, record) = operation.first(store, (&dir, sealed.tree), &miss.invocation)?;
                if first != dir {
                    store.remove_out(&dir);
                    written.clear();
                }
                written.push(record);
                first
            }
            _ => dir.clone(),
        };
        // Discarding a duplicate output must keep its index in the flush. Publish the index before its result.
        written.extend(operation.observe(store, &miss.invocation, (miss.sets, observed.path_set()), &miss.lines)?);
        let recorded = Recorded {
            dir: first,
            tree: sealed.tree,
            artifacts,
            shared,
            consumed: miss.consumed,
            runs: miss.runs,
            observed,
            diagnostics,
            found,
            duration,
            front,
            purity,
            operation: operation.id().to_owned(),
        };
        if let Some(team) = &miss.team {
            team.stage(store, &recorded, verified && recorded.dir == dir)?;
        }
        let key = recorded.publication_key(&miss.invocation, &miss.workspace);
        let winner = match key.filter(|_| verified) {
            Some(key) => {
                let (winner, record) = operation.record(store, (&key, &miss.invocation), recorded)?;
                written.push(record);
                winner
            }
            None => recorded,
        };
        // rustc validates its own state. A result that the store keeps, also for one workspace, keeps the slot.
        let kept = verified && winner.dir == dir && !matches!(winner.purity, Purity::Impure(_));
        let state = miss.slot.filter(|_| kept).map(|slot| (miss.operation, slot));
        let listing = sealed.listing.filter(|_| winner.dir == dir);
        Ok(Stage::Recorded(
            winner,
            sealed.tree,
            written,
            listing,
            miss.claim,
            state,
            miss.invocation,
        ))
    }
}

/// Every error must point to source bytes that the compiler read. A process failure cannot stand for a source error.
fn source_errors(diagnostics: &[Reported], observed: &Observed) -> bool {
    let files: FastSet<_> = observed
        .paths
        .iter()
        .filter(|(_, look, digest)| *look == Look::Content && digest.is_some())
        .map(|(name, _, _)| Path::new(name))
        .collect();
    let mut found = false;
    for diagnostic in diagnostics.iter().filter(|d| d.is_error()) {
        let Some(span) = diagnostic.source_error() else {
            return false;
        };
        if !files.contains(Path::new(&span.file)) {
            return false;
        }
        found = true;
    }
    found
}

/// Whether plain ASCII source excludes every changed extern name, even during tentative resolution. A comment or a
/// literal cannot name an extern. Decline attributes, macros, explicit externs and lexical errors. Without a macro, the
/// source has the same tokens in the newest edition, which reserves the most of them.
pub(super) fn excludes_externs(source: &str, names: &[String]) -> bool {
    source.is_ascii()
        && rsc_syntax::lex(source.as_bytes(), rsc_syntax::Edition::E2024).all(|token| {
            token.error.is_none()
                && source.get(token.range).is_some_and(|text| {
                    let name = text.strip_prefix("r#").unwrap_or(text);
                    !matches!(name, "!" | "#" | "extern") && !names.iter().any(|alias| alias == name)
                })
        })
}

/// Whether a discovered value or a warning of the run of a build script holds the name of its output directory `dir`.
/// Only the first occurrence of the directory in a value becomes a symbol (`run::part`), and a warning keeps its text.
fn names(found: &Found, diagnostics: &[Reported], dir: &str) -> bool {
    let mut text = Writer::into(Vec::new());
    found.encode(&mut text);
    crate::format::rustc::encode(diagnostics, &mut text);
    String::from_utf8_lossy(&text.finish()).contains(dir.rsplit('/').next().unwrap_or(dir))
}

/// The last result of one action that a lookup took from the store ([`Exec::lookup`]) or that a tracked run gave. The
/// build remembers it with the reads that keyed it. The key holds the root, the store, and the mode. It also holds the
/// unit of the action and its context. A script runs in the context of a unit. A plain library can use the
/// invocation without library digests as its context. A change of digest then requires proof from the compiler record.
/// A later build checks those reads, the invocation and each variable of the set.
#[derive(Debug)]
pub(crate) struct Recall;

impl Query for Recall {
    const NAME: &'static str = "Recall";
    type Key = (Root, (PathBuf, Mode), (B3, Option<B3>));
    type Value = Recalled;

    /// Only a build gives a value. A record whose read changed gives none until a build remembers it again, so each
    /// reader of the record is changed.
    async fn compute(_: &mut Cx<'_>, _: &Self::Key) -> Result<Recalled, Failure> {
        Err(Vec::new())
    }
}

/// What a build remembers of the result of one action ([`Recall`]).
#[derive(Debug)]
pub(crate) struct Recalled {
    /// The result, the key of its record, and the tree of its output directory.
    done: Done,
    key: B3,
    tree: B3,
    /// The variables of the observed set that the result matched, and the digest of their values in that lookup.
    env: Vec<String>,
    values: B3,
}

impl Persist for Recalled {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.done.encode(e);
        e.digest(&self.key);
        e.digest(&self.tree);
        self.env.encode(e);
        e.digest(&self.values);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            done: Done::decode(d)?,
            key: d.digest()?,
            tree: d.digest()?,
            env: Persist::decode(d)?,
            values: d.digest()?,
        })
    }
}

/// The digest of the values `env` of the variables of an observed set, which a recall compares ([`Recalled`]).
fn values(env: Vec<(String, Option<B3>)>) -> B3 {
    Observed { paths: Vec::new(), env }.digest()
}

impl Exec<'_> {
    /// Whether the compiler's backend can read loader inputs that the action cannot certify.
    pub(super) fn opaque_backend(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        let names = self.names.read();
        !run && index < self.lowering.len()
            && self.lowering.opaque_backend(self.units, &names, unit)
            && self.observed_backend(&names, index).is_none()
    }

    /// The selected image outside the compiler, on a host whose dynamic loader reports both candidate paths and mapped
    /// images.
    fn observed_backend(&self, names: &Interner, index: usize) -> Option<&crate::toolchain::Backend> {
        if !cfg!(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))
            || (self.lowering.compilers.iter()).all(|compiler| compiler.backends.is_empty())
        {
            return None;
        }
        let (unit, run) = self.lowering.unit(index);
        if run || index >= self.lowering.len() || crate::sys::fs::boot().is_none() {
            return None;
        }
        // Project loader settings can redirect diagnostics or select another loader namespace.
        if self.host.iter().chain(&self.entries).any(|(name, _)| {
            name.to_str()
                .is_some_and(|name| name.starts_with("LD_") || name.starts_with("DYLD_"))
        }) {
            return None;
        }
        (self.lowering.backend_library(self.units, names, unit)).filter(|backend| !backend.distribution)
    }

    /// A library without a reader can keep its incremental objects. A library with readers needs the
    /// complete lookup of every program before a compiler can take its output.
    fn retains(&self, index: usize, invocation: &B3) -> bool {
        // A changed flag, build script or dependency already rules out the previous program.
        if let Some((producer, prior)) = self.probe
            && producer == index
        {
            return prior == *invocation || prior == retained_library(invocation);
        }
        self.nodes() == self.lowering.len()
            && self.again.is_empty()
            && self.team.is_none()
            && self.candidate.is_none()
            && !self.dependencies.consumed(index)
            && self.library_producer(index)
            && self.lowering.slot_unit(self.units, &self.names.read(), index).is_some()
    }

    /// Looks up the invocation digest `invocation` of action `index`, and before it that of a result of the team store
    /// ([`Exec::restored`]).
    pub(super) async fn lookup(
        &mut self,
        cx: &mut Cx<'_>,
        (index, invocation): (usize, B3),
        access: Access,
    ) -> Result<Result<Reused, Keyed>, Failed> {
        if let Some(shared) = self.restored(index, &invocation)
            && let Ok(reused) = self.find(cx, (index, shared), access).await?
        {
            return Ok(Ok(reused));
        }
        if !self.retains(index, &invocation) {
            return self.find(cx, (index, invocation), access).await;
        }
        // Try the last successful key first. A failed caller can leave a second archive, and an
        // unchanged build can still recall the first without consulting the store.
        let retained = retained_library(&invocation);
        if self
            .before
            .get(&self.identity(index))
            .is_some_and(|&(prior, _)| prior == invocation)
        {
            let previous = self.find(cx, (index, invocation), access).await?;
            if previous.is_err()
                && let Ok(hit) = self.find(cx, (index, retained), access).await?
            {
                return Ok(Ok(hit));
            }
            return Ok(previous);
        }
        if let Ok(hit) = self.find(cx, (index, retained), access).await? {
            return Ok(Ok(hit));
        }
        self.find(cx, (index, invocation), access).await
    }

    /// Checks each observed set of the invocation digest `invocation` of action `index` against its inputs, and gives
    /// an earlier result or the checked sets. A build or a check first recalls the result of the last lookup
    /// ([`Recall`]).
    async fn find(
        &mut self,
        cx: &mut Cx<'_>,
        (index, invocation): (usize, B3),
        access: Access,
    ) -> Result<Result<Reused, Keyed>, Failed> {
        if self.opaque_backend(index) {
            return Ok(Err(Keyed {
                invocation,
                prediction: invocation,
                sets: Vec::new(),
                checked: Vec::new(),
            }));
        }
        if !self.place_artifacts(cx, index, access).await? {
            return Ok(Err(Keyed {
                invocation,
                prediction: invocation,
                sets: Vec::new(),
                checked: Vec::new(),
            }));
        }
        // No saved result ends a second run. Its claim and its directory take a name of their own.
        if let Some(again) = self.again.get(&index) {
            let now = self.now(cx, index, &again.saved.observed.path_set()).await?;
            let mut key = Encoder::new(Domain::Fingerprint);
            key.str("second run");
            key.str(&self.shared.id);
            key.u64(index as u64);
            return Ok(Err(Keyed {
                invocation,
                prediction: key.finish(),
                sets: Vec::new(),
                checked: vec![now],
            }));
        }
        let recall = self.recall(index);
        if let Some(key) = &recall
            && let Some(reused) = self.recalled(cx, (index, invocation), key, access).await?
        {
            return Ok(Ok(reused));
        }
        let start = cx.runtime().trace().map(|trace| trace.now());
        let save = recall.as_ref().filter(|_| access != Access::Read);
        let mut looked = self.looked(cx, (index, invocation), access, save).await;
        if access == Access::Build
            && let Ok(Err(miss)) = &looked
            && let Some(inputs) = self.proposed(cx, index)
            && let Some(hit) = self.accepted(cx, index, miss, inputs).await?
        {
            looked = Ok(Ok(hit));
        }
        if let (Some(trace), Some(start)) = (cx.runtime().trace(), start) {
            let (unit, run) = self.lowering.unit(index);
            let names = self.names.read();
            let unit = &self.units.units[unit];
            trace.span("lookup", names.text(unit.package), start, |w| {
                w.key("crate");
                w.string(names.text(unit.krate));
                w.key("run");
                w.bool(run);
            });
        }
        looked
    }

    /// Only the saved check during acceptance can consult its proposal. Recompute the complete invocation,
    /// including the private scope, with the saved compiler, flags and dependencies. No draft reads a saved result.
    fn proposed(&self, cx: &mut Cx<'_>, index: usize) -> Option<(B3, B3)> {
        let done = cx.lent::<super::Accepted>()?.0.actions.get(index)?.as_ref()?;
        let (unit, run) = self.lowering.unit(index);
        let u = &self.units.units[unit];
        if run
            || self.candidate.is_some()
            || self.team.is_some()
            || self.lowering.mode != Mode::Check
            || !self.lowering.checks(unit)
            || !u.member()
            || u.kind != CrateKind::Lib
            || u.harness
            || !u.inputs.iter().all(|input| matches!(input, Input::Link { .. }))
            || !self.units.codegen[u.codegen.index()].rustflags.is_empty()
            || self.lowering.processes(self.units, &self.names.read(), index)
            || done.unit != u.id
            || done.run
            || done.impure.is_some()
            || done.rejected
        {
            return None;
        }
        (self.encode(index, Files::Proposed) == done.invocation).then_some((done.invocation, done.observed))
    }

    /// Recheck the observations in the saved workspace. Only a portable success can supply the saved result.
    /// Register its sealed tree under the saved invocation so later evidence queries can find the producer.
    async fn accepted(
        &mut self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &Keyed,
        (private, observed): (B3, B3),
    ) -> Result<Option<Reused>, Failure> {
        let key = store::key(&private, &observed);
        let store = self.store.clone();
        let Some((owner, record)) = cx
            .runtime()
            .blocking(0, move || store.read_with_owner(&key).ok().flatten())
            .await
        else {
            return Ok(None);
        };
        if owner != private
            || record.purity != Purity::Tracked
            || record.dir.is_empty()
            || record.publication_key(&private, &self.workspace) != Some(key)
            || record.diagnostics.iter().any(Reported::is_error)
        {
            return Ok(None);
        }
        let set = record.observed.path_set();
        if self.now(cx, index, &set).await? != record.observed || !self.intact(cx.runtime(), &record).await {
            return Ok(None);
        }
        let invocation = miss.invocation;
        let key = store::key(&invocation, &observed);
        let operation = self.begun(cx).await?;
        let (store, lines, sets) = (self.store.clone(), self.text(index), miss.sets.clone());
        let publish = move || {
            let path = operation.observe(&store, &invocation, (sets, set), &lines)?;
            let (_, result) = operation.record(&store, (&key, &invocation), record)?;
            Ok::<_, std::io::Error>((path, result))
        };
        let (path, result) = cx
            .runtime()
            .blocking(0, publish)
            .await
            .map_err(|error| vec![store_error(&error)])?;
        self.written.extend(path);
        self.written.push(result);
        self.reuse(cx, index, (invocation, observed), key, Access::Build, None)
            .await
    }

    /// Looks up the result in the store. Saves each read of a successful lookup under `recall`.
    async fn looked(
        &mut self,
        cx: &mut Cx<'_>,
        (index, invocation): (usize, B3),
        access: Access,
        recall: Option<&<Recall as Query>::Key>,
    ) -> Result<Result<Reused, Keyed>, Failed> {
        let since = cx.mark();
        if access == Access::Read {
            cx.get::<Digest>(&self.store.invocation_path(&invocation)).await?;
        }
        let store = self.store.clone();
        let index_hint = Arc::clone(&self.result_index);
        // A documentation group records the recipes of all its steps through its own publisher.
        let recover = access == Access::Build && index < self.lowering.len();
        let first = self.bound_key(index, invocation);
        let (mut sets, recovered) = cx
            .runtime()
            .blocking(0, move || {
                let sets = store.sets(&invocation);
                if sets.is_empty() && recover {
                    return (store.recover_sets(&invocation, &first, &index_hint), true);
                }
                (sets, false)
            })
            .await;
        let mut prediction = invocation;
        let mut checked = Vec::with_capacity(sets.len());
        for (newest, set) in sets.iter().enumerate() {
            let now = self.now(cx, index, set).await?;
            let observed = now.digest();
            let key = store::key(&invocation, &observed);
            if newest == 0 {
                prediction = key;
            }
            // A rename also takes each result that the saved workspace keeps for itself.
            let saved = (self.candidate.as_ref()).and_then(|view| Some(store::local(&key, view.rename.as_deref()?)));
            for key in [key, store::local(&key, &self.workspace)].into_iter().chain(saved) {
                // A cached source error needs the same draft alias checks as a successful result.
                let Some(reused) = self
                    .reuse(cx, index, (invocation, observed), key, access, None)
                    .await
                    .transpose()
                else {
                    continue;
                };
                let now = if let Some(view) = &self.candidate {
                    let (view, root) = (Arc::clone(view), self.root.clone());
                    cx.runtime()
                        .blocking(0, move || {
                            if let Some(refused) = now
                                .paths
                                .iter()
                                .find_map(|(name, look, _)| view.alias(&root, name, *look))
                            {
                                return Err(vec![refused]);
                            }
                            Ok(now)
                        })
                        .await?
                } else {
                    now
                };
                let reused = reused?;
                if recovered {
                    let operation = self.begun(cx).await?;
                    let (store, lines, set) = (self.store.clone(), self.text(index), set.clone());
                    let path = cx
                        .runtime()
                        .blocking(0, move || operation.restore_set(&store, &invocation, &lines, &set))
                        .await
                        .map_err(|error| vec![store_error(&error)])?;
                    self.written.extend(path);
                }
                if let Some(recall) = recall.filter(|_| self.removed_program(index).is_none()) {
                    let result = (&reused.done, reused.key, reused.tree);
                    self.remember(cx, recall, result, (&set.env, now.env), since).await?;
                }
                return Ok(Ok(reused));
            }
            checked.push(now);
        }
        // Only a validated result can restore its declarations. A miss starts with the inputs of a new invocation.
        if recovered {
            sets.clear();
            checked.clear();
            prediction = invocation;
        }
        Ok(Err(Keyed {
            invocation,
            prediction: self.bound_key(index, prediction),
            sets,
            checked,
        }))
    }

    /// The key of the result that a build remembers for action `index` ([`Recall`]). `None` for a step of a doc
    /// request, and for a compile of a compile-fail case, whose diagnostics are its outcome.
    fn recall(&self, index: usize) -> Option<<Recall as Query>::Key> {
        // A recalled result omits the observed paths that a private check must admit again.
        if self.candidate.is_some() || index >= self.lowering.len() || self.ui(index) {
            return None;
        }
        let (unit, run) = self.lowering.unit(index);
        let context = if run {
            let (_, context) = self.lowering.runs.get(index - self.lowering.package.len())?;
            Some(self.units.units[context.index()].id)
        } else if self.plain_library(unit) {
            let context = self.encode(index, Files::Names);
            Some(self.team_key(index, &context).unwrap_or(context))
        } else {
            None
        };
        let place = (self.store.root().to_path_buf(), self.lowering.mode);
        Some((self.project.clone(), place, (self.units.units[unit].id, context)))
    }

    /// A plain library can use the unused alias report after checking each dependency path.
    /// A script, a macro, a backend or a user flag can read a library outside name resolution.
    fn plain_library(&self, unit: usize) -> bool {
        let u = &self.units.units[unit];
        let codegen = self.units.units[self.lowering.twin(unit)].codegen;
        u.kind == CrateKind::Lib
            && u.member()
            && !u.harness
            && u.crate_types.0.is_empty()
            && self.lowering.unused_externs[unit]
            && !self.lowering.runs_clippy(unit)
            && !u.inputs.is_empty()
            && u.inputs.iter().all(|input| matches!(input, Input::Link { .. }))
            && self.units.codegen[codegen.index()].rustflags.is_empty()
            && !self.lowering.processes(self.units, &self.names.read(), unit)
    }

    /// Reuses the last lookup of action `index` if its reads, invocation and variables still match.
    async fn recalled(
        &mut self,
        cx: &mut Cx<'_>,
        (index, invocation): (usize, B3),
        key: &<Recall as Query>::Key,
        access: Access,
    ) -> Result<Option<Reused>, Failed> {
        let (_, _, (_, context)) = key;
        let plain = context.is_some() && !self.lowering.unit(index).1;
        if access == Access::Read && !plain {
            return Ok(None);
        }
        let candidate = |recalled: &Recalled| {
            if recalled.done.invocation == invocation {
                access != Access::Read
            } else {
                plain && !recalled.done.diagnostics
            }
        };
        let Some(recalled) = cx.recall::<Recall>(key, candidate).await? else {
            return Ok(None);
        };
        // The variables of the host, of the root `[env]`, and of Xcode are reads of the build, not of the lookup.
        if values(self.env_now(cx, index, &recalled.env).await?) != recalled.values {
            return Ok(None);
        }
        let previous = &recalled.done;
        let proof = (previous.invocation != invocation).then_some(recalled.tree);
        if previous.diagnostics || proof.is_some() {
            let inputs = (previous.invocation, previous.observed);
            return self.reuse(cx, index, inputs, recalled.key, access, proof).await;
        }
        Ok(Some(Reused {
            done: recalled.done.clone(),
            key: recalled.key,
            tree: recalled.tree,
        }))
    }

    /// Remembers `done`, a result whose record has the key `key` and whose output directory has the tree `tree`, at
    /// `recall` for the next build ([`Recall`]). Its reads are those after `since`.
    async fn remember(
        &self,
        cx: &mut Cx<'_>,
        recall: &<Recall as Query>::Key,
        (done, key, tree): (&Done, B3, B3),
        (names, env): (&[String], Vec<(String, Option<B3>)>),
        since: Mark,
    ) -> Result<(), Failure> {
        // A rejected check replays its diagnostic record. Only successful actions can enter build history.
        if done.rejected {
            return Ok(());
        }
        let recalled = Recalled {
            done: done.clone(),
            key,
            tree,
            env: names.to_vec(),
            values: values(env),
        };
        cx.remember::<Recall>(recall, recalled, since).await
    }

    /// Remembers `done`, the result of a run of action `index`, for the next build ([`Recall`]). A run with no record,
    /// a run whose input changed while it ran, and a set that reads another digest now stay out.
    pub(super) async fn remember_run(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        (done, key, tree): (&Done, Option<B3>, B3),
        (set, observed): (&PathSet, B3),
        since: Mark,
    ) -> Result<(), Failure> {
        let (Some(recall), Some(key)) = (self.recall(index), key) else {
            return Ok(());
        };
        if self.drift.iter().any(|&(at, ..)| at == index) {
            return Ok(());
        }
        let now = self.now(cx, index, set).await?;
        if now.digest() != observed {
            return Ok(());
        }
        self.remember(cx, &recall, (done, key, tree), (&set.env, now.env), since)
            .await
    }

    /// Places each artifact file that the test crate of action `index` takes, before the check of its sets reads one. A
    /// lookup that only reads places nothing, and gives false when a path does not hold the file of this build.
    async fn place_artifacts(&self, cx: &mut Cx<'_>, index: usize, access: Access) -> Result<bool, Failed> {
        let (unit, false) = self.lowering.unit(index) else {
            return Ok(true);
        };
        for file in self.artifacts(unit) {
            if access == Access::Read {
                let stored = self.store.path(&file.source);
                if *cx.get::<Digest>(&file.path).await? != *cx.get::<Digest>(&stored).await? {
                    return Ok(false);
                }
                continue;
            }
            let store = self.store.clone();
            let placed = cx.runtime().blocking(usize::MAX, move || file.place(&store)).await;
            let Some(path) = placed.map_err(|error| vec![error])? else {
                continue;
            };
            cx.renew::<Digest>(&path).await?;
            // Each worktree links the stored file, which moves its change time.
            cx.linked(&path)?;
        }
        Ok(true)
    }

    /// Each artifact variable of the compile of action `index` whose file its key does not hold, with the producer of
    /// the file ([`Symbol::Taken`]).
    pub(super) fn taken(&self, index: usize) -> Vec<(String, usize)> {
        let (unit, run) = self.lowering.unit(index);
        let unit = &self.units.units[unit];
        if run || unit.kind == CrateKind::Build || unit.test_binary() {
            return Vec::new();
        }
        let variables = artifact_variables(self.units, &self.names.read(), unit).into_iter();
        variables.map(|(name, _, producer)| (name, producer.index())).collect()
    }

    /// The name in an observed set of each artifact file that the test crate of action `index` takes.
    fn artifact_names(&self, index: usize, top: Option<&Path>) -> Vec<OsString> {
        let files = self.artifacts(self.lowering.unit(index).0);
        let names = files.iter().map(|file| trace::name((&self.root, top), &file.path));
        names.collect()
    }

    /// Creates the package of a compile-fail case before checking the files that the compiler observed.
    async fn case_project(&self, cx: &mut Cx<'_>, index: usize) {
        // The project of trybuild of a case exists before the check of its sets, so a result whose macro found no file
        // there answers no build that writes the file. A write that fails here fails at the start of the
        // case, which writes it again.
        if let (unit, false) = self.lowering.unit(index)
            && self.units.units[unit].set.is_some()
        {
            let project = self.project(&self.names.read(), unit);
            let created = cx
                .runtime()
                .blocking(project.1.len(), move || super::cases::create(&project));
            created.await.unwrap_or_default();
        }
    }

    /// Reuses a previous invocation before taking its publication lock, or gives the key of the claim that the action
    /// takes before it runs. A miss is checked again under the lock. An action with no incremental slot claims its
    /// invocation. An incremental compile claims its prediction: the key of its newest path set with the inputs that
    /// it has now. So builds of equal inputs compile the unit once (P8-1), also in two worktrees, and a build after an
    /// edit waits for no compile of the earlier text. With no path set yet, the prediction is the invocation. An action
    /// whose result serves its workspace alone takes its claim in that workspace ([`Exec::bound_key`]).
    async fn cached(&mut self, cx: &mut Cx<'_>, index: usize) -> Result<Result<Done, B3>, Failed> {
        let identity = self.identity(index);
        // A second run claims its prediction too, which no other run has ([`Exec::lookup`]).
        let slot =
            self.again.contains_key(&index) || self.lowering.slot_unit(self.units, &self.names.read(), index).is_some();
        let impure = self.impure.contains_key(&identity);
        let mut invocation = self.invocation(index);
        // A ready archive needs no prediction. Reuse a previous metadata result only if its inputs still match.
        if let Some(library) = self.test_library(index)
            && self.done[library].is_some()
        {
            if !impure
                && self
                    .before
                    .get(&identity)
                    .is_some_and(|&(prior, _)| prior == invocation)
                && let Ok(reused) = self.lookup(cx, (index, invocation), Access::Cached).await?
            {
                return Ok(Ok(reused.done));
            }
            self.test_metadata.remove(&index);
            invocation = self.invocation(index);
        }
        let known = |key: B3| key == invocation || self.restored(index, &invocation) == Some(key);
        if impure || !slot && !self.before.get(&identity).is_some_and(|&(key, _)| known(key)) {
            return Ok(Err(self.bound_key(index, invocation)));
        }
        self.case_project(cx, index).await;
        Ok(match self.lookup(cx, (index, invocation), Access::Cached).await? {
            Ok(reused) => Ok(reused.done),
            Err(keyed) if slot => Err(keyed.prediction),
            Err(_) => Err(self.bound_key(index, invocation)),
        })
    }

    /// Takes the saved result of each build script and of each action that a script needs, with no claim. The schedule
    /// then goes on from these results. A run that is not tracked serves its build only. So a script whose last run was
    /// not tracked needs no worker, and it runs again here. False at the first other action with no saved result. The
    /// worker looks it up again, so no diagnostic goes out before the end, and the worker reports an error of the
    /// lookup.
    pub(super) async fn saved_scripts(&mut self, cx: &mut Cx<'_>) -> bool {
        let wanted = self.dependencies.wanted(self.units.units.len()..self.lowering.len());
        // The schedule reports a cycle.
        let order = self.dependencies.order().unwrap_or_default();
        self.speculative.fill(1);
        for index in order.into_iter().filter(|&index| wanted[index]) {
            let mut needs = self.dependencies.get(index).iter();
            if needs.any(|need| self.done[need.action as usize].is_none()) {
                return false;
            }
            if self.impure.contains_key(&self.identity(index)) {
                continue;
            }
            // `cached` skips the store for an action that this checkout never ran.
            let invocation = self.invocation(index);
            match self.lookup(cx, (index, invocation), Access::Cached).await {
                Ok(Ok(reused)) if !reused.done.rejected => self.done[index] = Some(reused.done),
                _ => return false,
            }
        }
        self.speculative.fill(0);
        true
    }

    /// Keys action `index`. Each path set of its invocation, with the digests
    /// and the values that it has now, gives a key. An earlier result of one ends it. Otherwise its output directory is
    /// created from the prediction, the key of its newest set, and it must run, for the reason that it gives.
    pub(super) async fn prepare(
        &mut self,
        cx: &mut Cx<'_>,
        index: usize,
        claim: Option<(B3, InvocationClaim)>,
    ) -> Result<Result<Done, Pending>, Failed> {
        let Some((claimed, claim)) = claim else {
            return Ok(self.cached(cx, index).await?.map_err(Pending::Claim));
        };
        self.case_project(cx, index).await;
        let mut source_files = Vec::new();
        if !self.units.source_files.is_empty() && self.lowering.unit(index).1 {
            self.dependency_files(cx, index, &mut source_files).await?;
        }
        let earlier = self.lookup(cx, (index, self.invocation(index)), Access::Build).await?;
        let Keyed {
            invocation,
            prediction,
            sets,
            checked,
        } = match earlier {
            Ok(reused) => return Ok(Ok(reused.done)),
            Err(keyed) => keyed,
        };
        let producer = self.library_producer(index);
        // Another worktree can publish the first input set while we wait. Release the broad claim before
        // taking the edit's claim. Only the invocation can switch, so we repeat the lookup at most once.
        // Library metadata stays with its original publisher.
        if claimed == invocation
            && prediction != invocation
            && !sets.is_empty()
            && !producer
            && self.lowering.slot_unit(self.units, &self.names.read(), index).is_some()
        {
            return Ok(Err(Pending::Claim(prediction)));
        }
        if let Some(view) = &self.candidate {
            let names = self.names.read();
            let unit = self.lowering.unit(index).0;
            let codegen = self.units.units[self.lowering.twin(unit)].codegen;
            // Project flags can select an output file even when rustc runs no other process.
            if self.lowering.processes(self.units, &names, index)
                || !self.units.codegen[codegen.index()].rustflags.is_empty()
            {
                let refused = match process::protects_saved_files() {
                    true if self.others(index) => None,
                    // The rule of the code of the user keeps the saved paths ([`Exec::keeps`]), so it keeps no saved
                    // file that has another name.
                    true => view.other_name(),
                    // The rule of Linux keeps each path outside the action, and that of Windows each file with two names.
                    false if view.rename.is_some() && process::protects_saved_contents() => None,
                    false => {
                        let package = names.text(self.units.units[unit].package);
                        let message = format!("this host cannot isolate writes for the draft of package `{package}`");
                        Some(Diagnostic::error("SR5038", message).help("save the document and run `sr check`"))
                    }
                };
                if let Some(refused) = refused {
                    return Err(vec![refused]);
                }
            }
        }
        let lines = self.text(index);
        let consumed = self.consumed(index);
        let unit = &self.units.units[self.lowering.unit(index).0];
        let named = |producer: u32| {
            self.lowering.unit(producer as usize).1
                || unit.files().any(|file| file.raw() == producer)
                || self.lowering.names_library(self.units, index, producer as usize)
        };
        let mut runs: Vec<String> = (consumed.iter())
            .filter(|&&(producer, _)| named(producer))
            .filter_map(|&(producer, _)| self.dir(producer as usize).map(str::to_owned))
            .collect();
        runs.sort_unstable();
        runs.dedup();
        let why = self.why(cx, index, invocation, &checked, (&lines, &consumed)).await;
        // The action starts with the variables that its newest set names. A compile with a new invocation starts as the
        // last one of its unit ended: with its variables, and on its own copy of `OUT_DIR` when it needed one. A script can
        // list its environment, so with those of another invocation it would keep a name that it no longer asks for.
        let run = self.lowering.unit(index).1;
        let mut names: Vec<String> = (checked.first().into_iter().flat_map(|set| &set.env))
            .map(|(name, _)| name.clone())
            .collect();
        let (shares, new) = (self.shares_out_dir(index), checked.is_empty() && !run);
        if (shares || new)
            && let Some(&last) = self.before.get(&self.identity(index))
        {
            let (store, workspace) = (self.store.clone(), self.workspace.clone());
            let read = move || {
                let last = super::recorded(&store, last, &workspace)?;
                Some((shares && owns(&store, &last.dir), last.observed.env))
            };
            if let Some((own, env)) = cx.runtime().blocking(0, read).await {
                if own {
                    self.own.insert(index);
                }
                if new {
                    names.extend(env.into_iter().map(|(name, _)| name));
                }
            }
        }
        let declared = self.declared(cx, index, &names);
        // The digests of the newest set are the base of each source that a diagnostic of the run names. A file that
        // changes while the run reads it has another digest, so an edit on that base is refused, never applied wrong.
        if cx.lent::<super::Report>().is_some_and(|report| report.needs_sources())
            && let Some(sources) = checked.first().and_then(super::sources)
        {
            self.bases.insert(index, sources);
        }
        let operation = self.begun(cx).await?;
        let metadata = if self.complete.borrow().contains(&index) {
            Some(self.complete_metadata(cx, &operation).await?)
        } else if self.asks(index) {
            self.link_facts(cx, &operation, index).await?
        } else {
            None
        };
        // A private copy can carry the same old source metadata as a local session. Check readers before either start.
        let fresh = producer && !self.retains(index, &invocation);
        let place = {
            let names = self.names.read();
            self.lowering.slot(self.units, &names, index).map(|mut plan| {
                if self.observed_backend(&names, index).is_some() {
                    let mut key = Encoder::new(Domain::Fingerprint);
                    key.str("backend slot");
                    key.digest(&plan.unit);
                    key.digest(&invocation);
                    let proved = |set: &&Observed| set.paths.iter().any(|(_, what, _)| *what == Look::Loader);
                    if let Some(set) = checked.first().filter(proved) {
                        // An external plugin can select another library from the project inputs.
                        key.digest(&set.digest());
                    } else {
                        // The first search has no proof. Its slot must start empty, including after interrupted compiles.
                        key.str(operation.id());
                        key.bytes(&native::bytes(operation.file("backend").as_os_str()));
                        plan.seed = false;
                    }
                    plan.unit = key.finish();
                }
                if self.again.contains_key(&index) {
                    plan.mode = super::verify::AGAIN;
                }
                // The next save continues from the state of a rename check, so that check takes the slot of the saved
                // workspace. A state that names its worktree stays in the slot of the copy.
                let saved = (self.candidate.as_ref().filter(|_| plan.seed)).and_then(|view| view.rename.as_deref());
                let start = if fresh {
                    store::SlotStart::Fresh
                } else if plan.seed && plan.mode != super::verify::AGAIN {
                    if producer
                        && process::protects_saved_files()
                        && !self.others(index)
                        && self.team.is_none()
                        && self.candidate.is_none()
                        && !plan.split
                        && self.units.codegen[unit.codegen.index()].rustflags.is_empty()
                    {
                        store::SlotStart::Borrow
                    } else {
                        store::SlotStart::Seed
                    }
                } else {
                    store::SlotStart::Local
                };
                (
                    Path::new(saved.unwrap_or(&self.workspace)).join(plan.unit.hex().digits(64)),
                    plan,
                    start,
                )
            })
        };
        // A shell variable can bind a result to its host. Both sides of a fresh team build must give OUT_DIR
        // the same name. The local claim and the checks of each observed input stay independent of this name.
        let shared = declared
            .is_empty()
            .then(|| self.shared_invocation(index, invocation))
            .flatten();
        let prediction = match shared {
            Some(key) if checked.is_empty() => self.bound_key(index, key),
            _ => prediction,
        };
        let store = self.store.clone();
        let dir = cx
            .runtime()
            .blocking(0, move || store.create_out(&prediction, run))
            .await
            .map_err(|error| vec![store_error(&error)])?;
        let team = match shared {
            Some(key) => self.team_build(cx, index, key, &operation, &dir).await,
            None => Ok(None),
        };
        let team = match team {
            Ok(Some(Ok(done))) => return Ok(Ok(done)),
            Ok(Some(Err(build))) => Some(Box::new(build)),
            Ok(None) => None,
            Err(error) => {
                self.store.remove_out(&dir);
                return Err(error);
            }
        };
        Ok(Err(Pending::Run(
            Box::new(Miss {
                team,
                invocation,
                claim: Some(claim),
                left: Writes::default(),
                started: Moment::default(),
                dir,
                consumed: consumed.iter().map(|&(_, digest)| digest).collect(),
                runs,
                operation,
                lines,
                declared,
                source_files,
                lacked: self.lacked(cx, index),
                metadata,
                copy: None,
                place,
                slot: None,
                relative_out: None,
                trace: None,
                programs: None,
                rule: Default::default(),
                #[cfg(windows)]
                draft: None,
                workspace: self.workspace.clone(),
                sets,
                proof: self.proves(index),
            }),
            why,
        )))
    }

    fn library_producer(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        let unit = &self.units.units[unit];
        !run && unit.kind == CrateKind::Lib && !unit.harness
    }

    /// Readies the start of `miss` once the action has its token: it takes the incremental slot of a compile, and
    /// copies the package of a run of a build script of a tree of the store. The copy runs beside the lane of the
    /// engine.
    pub(super) fn ready<'r>(
        &self,
        runtime: &'r rt::Context,
        index: usize,
        mut miss: Miss,
        token: &Token,
        disk: store::Budgets,
    ) -> impl Future<Output = (Miss, std::io::Result<()>)> + use<'r> {
        let libraries = match &miss.place {
            Some((_, plan, _)) if plan.libraries => self.library_files(self.lowering.unit(index).0),
            _ => Vec::new(),
        };
        let (unit, run) = self.lowering.unit(index);
        let stored = run && crate::toolchain::lower::base(&self.units.units[unit]) == Symbol::Store;
        let copy = stored.then(|| self.copy(index, &self.store.path(&miss.dir)));
        let relative = miss.place.as_ref().and_then(|(_, plan, _)| {
            if !plan.seed || !plan.through {
                return None;
            }
            // Rustc reads the output directory when it emits debug information, even with split debug files off.
            // A different name in the next worktree invalidates every code generation unit of a library.
            let u = &self.units.units[unit];
            let stable = plan.split
                || !self.lowering.checks(unit)
                    && !crate::toolchain::lower::linked(u)
                    && self.units.codegen[u.codegen.index()].debug != "none";
            #[cfg(target_os = "macos")]
            let stable = stable
                || crate::sys::process::program().is_some()
                    && self.xcode.is_some()
                    && self.lowering.mac_debug_link(self.units, &self.names.read(), index);
            #[cfg(windows)]
            let stable = stable || self.lowering.msvc_debug(self.units, unit);
            stable.then(|| self.root.clone()).zip(self.project.links())
        });
        let producer = self.library_producer(index);
        let slot = miss
            .place
            .take()
            .map(|(place, plan, start)| (place, plan, start, self.store.clone(), token.retained()));
        async move {
            if let Some((tree, package, copy)) = copy {
                let copied = move || {
                    crate::sys::fs::copy_stored(&tree, &package, &copy).at(&copy)?;
                    crate::sys::fs::stamp(&copy).at(&copy)
                };
                return match runtime.blocking(usize::MAX, copied).await {
                    Ok(stamp) => {
                        miss.copy = Some(stamp);
                        (miss, Ok(()))
                    }
                    Err(error) => (miss, Err(error)),
                };
            }
            let Some((place, plan, start, store, token)) = slot else {
                return (miss, Ok(()));
            };
            let tokens = runtime.tokens().clone();
            let (operation, dir) = (Arc::clone(&miss.operation), miss.dir.clone());
            let taken = token
                .prepare(runtime, move || {
                    let out = plan.through.then_some(dir.as_str());
                    let mut slot = operation.slot(
                        store,
                        (&place, plan.mode, start),
                        (out, plan.split),
                        &libraries,
                        disk,
                        Some(&tokens),
                    )?;
                    if !producer {
                        slot.metadata.clear();
                    }
                    let relative_out = match (relative, &slot.out) {
                        (Some((root, links)), Some(out)) => {
                            super::link::relative_output(&root, &links, slot.store.root(), out)
                                .ok()
                                .map(|(path, created)| {
                                    if created && plan.mode == super::verify::AGAIN {
                                        slot.temporary_link = Some((root, path.clone()));
                                    }
                                    path
                                })
                        }
                        _ => None,
                    };
                    Ok((slot, relative_out))
                })
                .await;
            match taken {
                Ok((slot, relative_out)) => {
                    miss.slot = Some(Arc::new(slot));
                    miss.relative_out = relative_out;
                    (miss, Ok(()))
                }
                Err(error) => (miss, Err(error)),
            }
        }
    }

    /// A test can import its own package through a development dependency. Only the compiler knows whether
    /// generated code uses that alias. Its last verdict predicts scheduling. The new verdict controls publication.
    pub(super) async fn predict_tests(&mut self, runtime: &rt::Context) {
        if !self.lowering.tests || self.before.is_empty() {
            return;
        }
        let mut candidates = Vec::new();
        for (index, unit) in self.units.units.iter().enumerate() {
            if !unit.harness
                || unit.kind != CrateKind::Lib
                || !self.lowering.unused_externs[index]
                || self.lowering.checks(index)
                || !self.lowering.compiler(unit).pipelined
                || !self.units.codegen[unit.codegen.index()].rustflags.is_empty()
            {
                continue;
            }
            let Some(&prior) = self.before.get(&(unit.id, false)) else {
                continue;
            };
            let mut own = unit.inputs.iter().filter_map(|input| match *input {
                Input::Link { name, unit } if self.lowering.package[unit.index()] == self.lowering.package[index] => {
                    Some((name, unit.index()))
                }
                _ => None,
            });
            let Some((name, library)) = own.next() else { continue };
            let producer = &self.units.units[library];
            // The other archives must still reach the link through complete direct inputs.
            if own.next().is_some()
                || producer.kind != CrateKind::Lib
                || !producer.crate_types.0.is_empty()
                || producer
                    .inputs
                    .iter()
                    .any(|input| matches!(input, Input::Link { .. }) && !unit.inputs.contains(input))
            {
                continue;
            }
            let alias = crate::toolchain::lower::crate_name(self.names.read().text(name)).into_owned();
            candidates.push((index, library, alias, prior));
        }
        if !candidates.is_empty() {
            let (store, workspace) = (self.store.clone(), self.workspace.clone());
            self.test_metadata = runtime
                .blocking(0, move || {
                    candidates
                        .into_iter()
                        .filter_map(|(index, library, alias, prior)| {
                            let record = super::recorded(&store, prior, &workspace)?;
                            let unused = record.diagnostics.iter().find_map(Reported::unused_externs)?;
                            unused.contains(&alias).then_some((index, (library, alias)))
                        })
                        .collect()
                })
                .await;
        }
    }

    pub(super) fn test_library(&self, index: usize) -> Option<usize> {
        self.test_metadata.get(&index).map(|&(library, _)| library)
    }

    pub(super) fn invocation(&self, index: usize) -> B3 {
        let base = self.encode(index, Files::Current);
        let shared = self.produces().then(|| self.team_key(index, &base));
        shared.flatten().unwrap_or(base)
    }

    /// The names that action `index` inherits, other than each entry that a build script gets only after a question
    /// ([`Exec::requested`]). Each action supplies its own temporary directory.
    pub(super) fn script_variables(&self, index: usize) -> impl Iterator<Item = &OsStr> {
        let run = self.lowering.unit(index).1;
        let given =
            move |(name, _): &&(OsString, OsString)| !run || !self.requested(index).any(|(known, _)| known == name);
        self.host
            .iter()
            .chain(self.entries.iter().filter(given))
            .map(|(name, _)| name.as_os_str())
            .filter(|name| name.to_str().is_none_or(|name| !trace::temporary(name)))
    }

    /// Each output read by action `index`, with its producer, in invocation order. The run record holds these values.
    pub(super) fn consumed(&self, index: usize) -> Vec<(u32, B3)> {
        let consumed = RefCell::new(Vec::new());
        self.encode(index, Files::Consumed(&consumed));
        consumed.into_inner()
    }

    /// Encodes the invocation of action `index`. All three uses share the same lowering and host inputs.
    fn encode(&self, index: usize, files: Files<'_>) -> B3 {
        let outputs = |action: u32, after: &str| {
            let name = after.trim_start_matches('/');
            let digest = (self.output(action as usize, name)).unwrap_or_else(|| B3::of(after.as_bytes()));
            if let Files::Consumed(consumed) = files {
                consumed.borrow_mut().push((action, digest));
            }
            digest
        };
        let found = |run: u32| self.found(run);
        let names = self.names.read();
        let test = self.test_library(index);
        let closures = |library: u32, metadata: bool| {
            self.closure_digest(&names, library as usize, metadata || test == Some(library as usize))
        };
        let closures =
            matches!(files, Files::Current | Files::Proposed).then_some(&closures as &dyn Fn(u32, bool) -> B3);
        let outputs = (!matches!(files, Files::Names)).then_some(&outputs as &dyn Fn(u32, &str) -> B3);
        let mut key = self
            .lowering
            .invocation((self.units, &names), index, outputs, Some(&found), closures);
        let (unit, run) = self.lowering.unit(index);
        if run {
            for name in self.script_variables(index) {
                key.script_variable(name);
            }
        }
        if !run
            && let Some(producer) = self.lowering.versioned_run(unit)
            && let Some(dir) = self.dir(producer as usize)
        {
            key.generated_directory(dir);
        }
        let (place, [_, dir]) = crate::toolchain::lower::package_dir(&names, &self.units.units[unit], None);
        if place == Symbol::ExternalRoot {
            key.external_package(&crate::sys::fs::normal(&self.root.join(dir)));
        }
        if let Some(backend) = self.observed_backend(&names, index) {
            let mut env = self.started(index);
            self.loader(index, &mut env);
            key.backend_host(crate::sys::fs::boot().unwrap_or_default(), &env, &backend.library);
        }
        self.lowering.lower_with(self.units, &names, index, test, &mut key);
        super::doc::arguments(self.lowering, index, self.doc_parts, &mut key);
        if matches!(files, Files::Proposed) {
            key.candidate(&self.root, None);
        } else if let Some(view) = self.candidate.as_ref().filter(|view| view.rename.is_none()) {
            key.candidate(&view.saved, view.document.as_ref().map(|(_, path)| path.as_path()));
        }
        for library in self.loaded(index) {
            key.loads(library);
        }
        let base = key.finish();
        if run || self.units.units[unit].kind != CrateKind::Lib || self.units.units[unit].harness {
            return base;
        }
        // Keep speculative and historical records out of the compiler input lookup.
        let mut source = Encoder::new(Domain::Fingerprint);
        source.str("verified library");
        source.digest(&base);
        source.finish()
    }

    /// The closure digest of `library`. Uses metadata when `metadata` holds. Includes the
    /// consumed file and its digest, then each linked library's closure digest. A proc macro holds its own
    /// dependencies, so its digest ends at its own file. The build keeps each digest whose libraries all have
    /// results, so a key costs its direct libraries, not its closure.
    pub(super) fn closure_digest(&self, names: &Interner, library: usize, metadata: bool) -> B3 {
        let slot = usize::from(metadata);
        let mut kept = self.closures.borrow_mut();
        if let Some(digest) = kept[library][slot] {
            return digest;
        }
        let mut fresh: FastMap<usize, B3> = FastMap::default();
        // A walk without recursion: a library leaves the stack once each library that it links has a digest.
        let mut stack = vec![library];
        while let Some(&at) = stack.last() {
            if kept[at][slot].is_some() || fresh.contains_key(&at) {
                stack.pop();
                continue;
            }
            let links = self.links(at);
            let known = |next: &usize| kept[*next][slot].or_else(|| fresh.get(next).copied());
            let Some(digests) = links.iter().map(known).collect::<Option<Vec<B3>>>() else {
                stack.extend(links.iter().filter(|next| known(next).is_none()));
                continue;
            };
            stack.pop();
            let mut e = Encoder::new(Domain::Closure);
            self.lowering.file(self.units, names, at, metadata, |parts| {
                let file = parts.concat();
                e.str(&file);
                e.digest(
                    &self
                        .output(at, file.trim_start_matches('/'))
                        .unwrap_or_else(|| B3::of(file.as_bytes())),
                );
            });
            e.seq(&digests, |e, digest| e.digest(digest));
            let digest = e.finish();
            if self.done[at].is_some() && links.iter().all(|&next| kept[next][slot].is_some()) {
                kept[at][slot] = Some(digest);
            } else {
                fresh.insert(at, digest);
            }
        }
        (kept[library][slot].or_else(|| fresh.get(&library).copied())).expect("the walk gives each library a digest")
    }

    /// The libraries that the compile of unit `at` links. A proc macro holds its own dependencies, so it names none.
    fn links(&self, at: usize) -> Vec<usize> {
        let unit = &self.units.units[at];
        (unit.inputs.iter())
            .filter(|_| unit.kind != CrateKind::ProcMacro)
            .filter_map(|input| match *input {
                Input::Link { unit, .. } => Some(unit.index()),
                Input::File { .. } | Input::Run(_) | Input::Exe(_) => None,
            })
            .collect()
    }

    /// The bytes of the library files that the compile of `index` reads. A metadata consumer counts only metadata.
    /// Each library counts once. A file without a result yet adds its current size, if available.
    fn mapped(&self, index: usize) -> u64 {
        let metadata = self.lowering.reads_metadata(self.units, index);
        let test = self.test_library(index);
        let names = self.names.read();
        let mut sizes = self.sizes.borrow_mut();
        let mut bytes = 0u64;
        for library in &self.units.libraries(index) {
            let at = library.index();
            let metadata = metadata || test == Some(at);
            let slot = usize::from(metadata);
            let size = sizes[at][slot].unwrap_or_else(|| {
                let mut size = 0u64;
                if let Some(dir) = self.dir(at) {
                    self.lowering.file(self.units, &names, at, metadata, |parts| {
                        let file = self.store.path(dir).join(parts.concat().trim_start_matches('/'));
                        size = size.saturating_add(std::fs::metadata(file).map_or(0, |file| file.len()));
                    });
                }
                if self.done[at].is_some() {
                    sizes[at][slot] = Some(size);
                }
                size
            });
            bytes = bytes.saturating_add(size);
        }
        bytes
    }

    /// What the run of action `run` discovered, once it has a result.
    pub(super) fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.done.get(run as usize)?.as_ref()?.found.clone()
    }

    /// The operation of the build: the one that its first write began, else a new one.
    pub(super) async fn begun(&mut self, cx: &mut Cx<'_>) -> Result<Arc<Operation>, Failed> {
        if let Some(operation) = &self.operation {
            return Ok(Arc::clone(operation));
        }
        let shared = Arc::clone(&self.shared);
        let begun = cx.runtime().blocking(0, move || shared.operation()).await;
        let operation = begun.map_err(|error| vec![store_error(&error)])?;
        self.operation = Some(Arc::clone(&operation));
        Ok(operation)
    }

    /// Source attributes can enable a full graph query. Share the resolved view with the other actions.
    /// If the graph is unavailable, Clippy can still read the workspace declarations offline.
    async fn link_facts(
        &mut self,
        cx: &mut Cx<'_>,
        operation: &Operation,
        index: usize,
    ) -> Result<Option<Arc<ScriptView>>, Failed> {
        let (unit, run) = self.lowering.unit(index);
        if !self.facts {
            self.facts = true;
            // Each Cargo query and served file records its own dependency through `view::Answer`.
            if let Ok(facts) = cx.prepare::<view::Facts>(&self.project).await {
                self.served = Some(self.place_facts(cx, facts, &operation.reports()).await?);
            }
        }
        // The root lock omits the separate trial workspace. Its declarations still answer Clippy.
        if run || !self.lowering.runs_clippy(unit) {
            return Ok(None);
        }
        let fuzz = self.names.read().text(self.units.units[unit].dir) == crate::project::import::FUZZ;
        if self.served.is_none()
            || fuzz
                && crate::project::import::separate_trial(cx, &self.project, Path::new(crate::project::import::FUZZ))
                    .await?
        {
            if self.workspace_view.is_none() {
                let facts = cx.get::<view::CargoWorkspace>(&(self.project.clone(), true)).await?;
                self.workspace_view = Some(Arc::new(self.private_view(cx, operation, facts).await?));
            }
            return Ok(self.workspace_view.clone());
        }
        Ok(None)
    }

    /// Publishes a complete view under a new report directory. Concurrent scripts keep their original view.
    async fn complete_metadata(&mut self, cx: &mut Cx<'_>, operation: &Operation) -> Result<Arc<ScriptView>, Failed> {
        let facts = cx.get::<view::CargoMetadata>(&self.project).await?;
        Ok(Arc::new(self.private_view(cx, operation, facts).await?))
    }

    /// Link immutable facts in a separate directory. Running actions keep their original view.
    async fn private_view(
        &mut self,
        cx: &mut Cx<'_>,
        operation: &Operation,
        facts: crate::engine::Value<String>,
    ) -> Result<ScriptView, Failed> {
        let reports = operation.report("metadata");
        let directory = reports.clone();
        cx.runtime()
            .blocking(0, move || std::fs::create_dir(&directory).at(&directory))
            .await
            .map_err(|error| vec![store_error(&error)])?;
        let served = self.place_facts(cx, facts, &reports).await?;
        Ok(ScriptView { reports, served })
    }

    fn served<'a>(&'a self, miss: &'a Miss) -> Option<&'a PathBuf> {
        // A trial answers Cargo queries from the facts. Direct file reads use the checkout, including native metadata.
        if self.project.trial.is_some() {
            return None;
        }
        miss.metadata.as_ref().map(|view| &view.served).or(self.served.as_ref())
    }

    /// A trial that reads a Cargo file also depends on the absence of a generated file at that path.
    /// After import the checkout can still hold the original bytes, but the same read can now use the generated file.
    pub(super) fn trial_files(&self, paths: &mut Vec<(OsString, Look, Option<B3>)>) {
        if self.project.trial.is_none() {
            return;
        }
        let mut files = FastSet::default();
        for index in 0..paths.len() {
            let (name, look, _) = &paths[index];
            if matches!(look, Look::Answer | Look::Search | Look::Sdk | Look::Served) {
                continue;
            }
            let path = Path::new(name);
            if matches!(
                path.file_name().and_then(OsStr::to_str),
                Some("Cargo.toml" | "Cargo.lock")
            ) && path.is_relative()
                && !path.starts_with("..")
                && files.insert(name.clone())
            {
                paths.push((name.clone(), Look::Served, None));
            }
        }
    }

    /// Links immutable facts beside the command report and returns the matching directory of Cargo files.
    async fn place_facts(
        &mut self,
        cx: &mut Cx<'_>,
        facts: crate::engine::Value<String>,
        reports: &Path,
    ) -> Result<PathBuf, Failed> {
        // A view of the declarations alone has no lock, because the resolved view failed.
        let lock = cx.prepare::<view::ServedLock>(&self.project).await.ok();
        let tree = (self.store).path(&view::directory(&facts, lock.as_deref().map(String::as_str)));
        self.store.hold(&tree);
        let served = tree.join("cargo");
        // The link is new: a running build script can read it, so no later action of this build links it again. An
        // earlier build of the operation can leave its link, as each context of `sr check --all-contexts` does, and
        // a round of `sr fix` can change the facts. Those builds run one after another, so the old link goes first:
        // on Windows a rename cannot replace a read-only file, and each file of the store is read-only.
        let path = reports.join("facts");
        let link = |tree: &Path, path: &Path| {
            match std::fs::remove_file(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                removed => removed,
            }
            .and_then(|()| std::fs::hard_link(tree.join("facts"), path))
            .at(path)
        };
        let (dir, at, bytes) = (tree.clone(), path.clone(), facts.len());
        let linked = match cx.runtime().blocking(0, move || link(&dir, &at)).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let last = self.store.path(&store::last_view(&self.workspace));
                let budget = cx.runtime().buffers().clone();
                let published = move || {
                    let lock = lock.as_deref().map(String::as_str);
                    let files = view::publish(budget, &tree, &facts, lock, &last)?;
                    link(&tree, &path).map(|()| files)
                };
                cx.runtime().blocking(bytes, published).await
            }
            linked => linked.map(|()| Vec::new()),
        };
        self.written.extend(linked.map_err(|error| vec![store_error(&error)])?);
        Ok(served)
    }

    /// Whether action `index` runs traced: it needs a trace ([`Exec::needs_trace`]), or the tracer of an outer run traces
    /// this subrosa, which then gives that tracer what each action did (`trace::delegate`).
    pub(super) fn traced(&self, index: usize) -> bool {
        crate::sys::tracer::traced() || self.needs_trace(index)
    }

    /// Whether action `index` needs a trace of its own: it starts processes, or compiles with search directories from a
    /// run or `rustflags`. Each compile of a compile-fail case does too: only a complete trace keeps the result of its
    /// failure. Each step of a doc request does: rustdoc writes no dep-info. A build with no tracer fails each such
    /// action. An action that only an outer run traces runs with no trace then, as it runs with no outer run: what
    /// observes a build never changes its outcome.
    pub(super) fn needs_trace(&self, index: usize) -> bool {
        self.candidate.is_some()
            || matches!(self.runs(index), Runs::Doc(_))
            || self
                .lowering
                .observes_native(self.units, &self.names.read(), index, |run| self.found(run))
    }

    /// Whether action `index` compiles a compile-fail case.
    pub(super) fn ui(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        !run && self.units.units[unit].kind == CrateKind::Ui
    }

    /// Whether the process of action `index`, which ended with `status`, gives a result: it exited with 0, or it
    /// compiled a compile-fail case and exited, as rustc exits after an error.
    pub(super) fn gives(&self, index: usize, status: process::Status) -> bool {
        match status {
            process::Status::Exited(0) => true,
            process::Status::Exited(_) => self.ui(index),
            _ => false,
        }
    }

    /// Only a versioned editor check can share source errors. Its invocation keys the saved workspace and document.
    pub(super) fn draft_compile(&self, index: usize) -> bool {
        if self.lowering.mode != Mode::Check || self.candidate.as_ref().is_none_or(|view| view.document.is_none()) {
            return false;
        }
        let (unit, run) = self.lowering.unit(index);
        !run && !self.ui(index) && !self.lowering.runs_clippy(unit)
    }

    /// Whether a failed compile of action `index` records its source errors: a versioned editor draft, or a check of a
    /// member of the saved workspace that loads the fact collector. That record keeps the facts of the failed check for
    /// the editor and for agents. The observed variables and each reuse stay as for any other check.
    pub(super) fn records_errors(&self, index: usize) -> bool {
        self.draft_compile(index) || self.keeps_facts(index)
    }

    /// Whether a failed check of action `index` keeps the facts that the collector wrote. A check whose errors are only
    /// denied Clippy lints publishes its result instead, as before (`Emitted::lint_failure` in the scheduler).
    fn keeps_facts(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        self.candidate.is_none()
            && !run
            && !self.ui(index)
            && self.lowering.collects(self.units, &self.names.read(), unit)
    }

    /// Whether action `index` can run build-time code: a run of a build script, or a compile that needs a trace. It gets
    /// the facts and `$CARGO`. The tracer of an outer run changes neither.
    fn asks(&self, index: usize) -> bool {
        self.lowering.unit(index).1 || self.needs_trace(index)
    }

    /// The paths and the variables of `set`, which action `index` observed, with the digests that they have now. Each one
    /// becomes an input of the outcome.
    pub(super) async fn now(&self, cx: &mut Cx<'_>, index: usize, set: &PathSet) -> Result<Observed, Failure> {
        let mut observed = observed_paths(cx, (&self.root, &self.project), set).await?;
        observed.env = self.env_now(cx, index, &set.env).await?;
        Ok(observed)
    }

    /// Whether the process of action `index` gets a path of the worktree: in a variable of its invocation, or in an
    /// entry of the root `[env]`. Code of the project, a build script or a proc macro, can take such a path from its
    /// whole environment with no read of a name, so its result serves this workspace alone. A package of the store
    /// gets no such path from its invocation, and its build script and its libraries get an entry only when their code
    /// asks for one ([`Exec::unasked`]). So each project shares its result.
    fn names_worktree(&self, index: usize) -> bool {
        let unasked = self.unasked(index);
        let given = |name: &OsStr| !unasked.iter().any(|(known, _)| *known == name);
        !self.unkeyed_env(index).paths.is_empty()
            || (self.entries.iter()).any(|(name, value)| Path::new(value).starts_with(&self.root) && given(name))
    }

    /// Whether the result of action `index` can serve this workspace alone: the action runs code of the project, a
    /// build script or a proc macro that its compile can load, and its process gets a path of the worktree
    /// ([`Exec::names_worktree`]). Such a run of a build script binds its result, and the trace of such a compile
    /// decides ([`Exec::binds`]).
    pub(super) fn bound(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        (run || self.lowering.expands[unit]) && self.names_worktree(index)
    }

    /// Whether the compile of action `index`, whose trace is `trace`, binds its result to this workspace: it can
    /// ([`Exec::bound`]), and a proc macro learned where it runs ([`trace::Asked`]) or read a variable that names a path
    /// of the worktree ([`UnkeyedEnv::paths`]), or it read a file below the root that neither its dep-info nor an argument
    /// of the linker names, and that is no source of its libraries (`undeclared`), or no trace shows what it learned. Each
    /// other variable that it read by its name is an input, so `clap`, which reads the name of the package, binds nothing.
    /// rustc asks for its working directory and its environment itself, and dep-info states the spelling of each file that
    /// rustc read. No record states the spelling of a read of a proc macro: an absolute name of one worktree reads that file
    /// in each other one.
    pub(super) fn binds(&self, index: usize, trace: Option<&trace::Trace>, undeclared: bool) -> bool {
        let placed = |trace: &trace::Trace| {
            let read = |path: &str| (trace.asked_by_code.keys()).any(|name| process::same_variable(name, path));
            trace.asked.loaded || self.unkeyed_env(index).paths.iter().any(|(path, _)| read(path))
        };
        self.bound(index) && (undeclared || trace.is_none_or(placed))
    }

    /// The library that the compile of action `index` loads as the code of its toolchain: a backend of a distribution
    /// component, or the fact collector, which subrosa builds from its own source and which the key holds. Neither reads
    /// file metadata, so the trace keys the replies of the compile as those of the tools of the toolchain.
    fn known_backend(&self, names: &Interner, index: usize) -> Option<PathBuf> {
        let (unit, run) = self.lowering.unit(index);
        let collects = !run && self.lowering.collects(self.units, names, unit);
        (self.lowering.backend_library(self.units, names, unit))
            .filter(|backend| !run && backend.distribution)
            .map(|backend| backend.library.clone())
            .or_else(|| self.compiler(unit).collector.clone().filter(|_| collects))
    }

    /// The key of the claim and of the output directory of action `index`, from `key`. The run of a build script whose
    /// invocation names a path of the worktree binds its result: no record states the spelling of a file that it read. It
    /// takes them in its workspace, so it waits for no run of another worktree, whose result it cannot take.
    fn bound_key(&self, index: usize, key: B3) -> B3 {
        match self.lowering.unit(index).1 && !self.unkeyed_env(index).paths.is_empty() {
            true => store::local(&key, &self.workspace),
            false => key,
        }
    }

    /// The variables that action `index` keys: each one of `read`, which its trace shows, and each one that a program can
    /// take from its whole environment with no read of a name. The run of a build script, and a compile with the empty
    /// name in `read`, keys each variable that it gets with a value that its invocation does not hold. A compile with
    /// [`trace::TABLE`] in `read` keys each entry of the root `[env]`.
    pub(super) fn supplied(&self, index: usize, read: Option<&FastSet<String>>) -> FastSet<String> {
        let has = |name| read.is_some_and(|read| read.contains(name));
        let listed = self.lowering.unit(index).1 || has("");
        let given = |(name, _): &(OsString, OsString)| Some(name.to_str()?.to_owned());
        let mut names: FastSet<String> = read.into_iter().flatten().cloned().collect();
        if listed {
            names.extend(self.host.iter().filter_map(given));
            names.extend(self.xcode_vars(index).into_iter().map(|(name, _)| name));
            names.extend(self.unkeyed_env(index).selected.into_iter().map(|(name, _)| name));
        }
        if listed || has(trace::TABLE) {
            names.extend(self.entries.iter().filter_map(given));
            names.extend(self.revisions.iter().map(|(name, _)| name.clone()));
        }
        names
    }

    /// The compiler of the unit `unit`.
    pub(super) fn compiler(&self, unit: usize) -> &Compiler {
        &self.compilers[self.lowering.compiler_at(&self.units.units[unit])]
    }

    /// The sink that resolves an invocation of the unit `unit` with the output directory `out` and the slot `slot`. It
    /// starts with the variables `env`.
    fn resolved<'e>(
        &'e self,
        (names, unit): (&'e Interner, usize),
        (out, slot): (&'e Path, Option<&'e Slot>),
        env: Vec<(OsString, OsString)>,
    ) -> Resolved<'e> {
        Resolved {
            exec: self,
            argument_store: &self.store,
            names,
            unit,
            out,
            slot,
            program: PathBuf::new(),
            dir: PathBuf::new(),
            args: Vec::new(),
            env,
        }
    }

    /// The variables of the invocation of action `index` whose values its key does not hold, with their values now.
    pub(super) fn unkeyed_env(&self, index: usize) -> UnkeyedEnv {
        let names = self.names.read();
        let (unit, run) = self.lowering.unit(index);
        let mut unkeyed = Unkeyed {
            resolved: self.resolved((&names, unit), (Path::new(""), None), Vec::new()),
            env: UnkeyedEnv::default(),
        };
        self.lowering.lower(self.units, &names, index, &mut unkeyed);
        if !run {
            unkeyed.env.selected.extend(self.revisions.iter().cloned());
            // A program that lists its environment also sees a new variable, so the names have a value too.
            let revisions = self.revisions.iter().map(|(name, _)| OsStr::new(name));
            let names: Vec<&OsStr> = self.script_variables(index).chain(revisions).collect();
            let names = names.join(OsStr::new("="));
            unkeyed.env.selected.push((trace::TABLE.to_owned(), Some(names)));
        }
        unkeyed.env
    }

    /// The variables of the host and of the root `[env]` that the process of action `index` starts with, other than those
    /// that its code did not ask for ([`Exec::unasked`]). A compile also gets the commit of `HEAD`
    /// ([`Exec::revisions`]). A script gets the variables that keep the time out of its archives and of its C code,
    /// unless `[env]` or the shell sets them. The date is the first one that a ZIP archive can hold. The script of a
    /// member gets no date, because it can show the time of the build to the users of the program.
    fn started(&self, index: usize) -> Vec<(OsString, OsString)> {
        const TIMES: [(&str, &str); 2] = [("ZERO_AR_DATE", "1"), ("SOURCE_DATE_EPOCH", "315532800")];
        let (unit, run) = self.lowering.unit(index);
        let times = if run {
            2 - usize::from(self.units.units[unit].member())
        } else {
            0
        };
        let times = TIMES[..times].iter().map(|&(name, value)| (name.into(), value.into()));
        let unasked = self.unasked(index);
        let given = |name: &OsStr| !unasked.iter().any(|(known, _)| *known == name);
        let entries = self.entries.iter().filter(|(name, _)| given(name));
        let revisions = (self.revisions.iter()).filter(|(name, _)| !run && given(OsStr::new(name)));
        let revisions = revisions.filter_map(|(name, value)| Some((OsString::from(name), value.clone()?)));
        times
            .chain(self.host.iter().chain(entries).cloned())
            .chain(revisions)
            .collect()
    }

    /// The digest of the path `name` now, which a run observed as `look`.
    pub(super) async fn digest(&self, cx: &mut Cx<'_>, name: &OsStr, look: Look) -> Result<Option<B3>, Failure> {
        observed_digest(cx, (&self.root, &self.project), name, look, None).await
    }

    /// The variable `name` of the root `[env]`, or else of the host, as an action receives it. An observed set keeps that
    /// value, not the value that the tool read: rustc on Windows puts the library directory of its target first in
    /// `PATH`.
    pub(super) fn given(&self, name: &str) -> Option<Value> {
        let same = |known: &OsStr| known.to_str().is_some_and(|known| process::same_variable(known, name));
        match (self.entries.iter().chain(&self.host)).find(|(known, _)| same(known)) {
            Some((_, value)) => Some(Some(value.clone())),
            None => (HOST.iter())
                .any(|known| process::same_variable(known, name))
                .then_some(None),
        }
    }

    /// Whether a path in `target/` can share a file that action `index` writes ([`Store::share`]): a test binary, a
    /// final file that no compile reads, or a library that a build places. Such a library is a proc macro of a member,
    /// or a library of a member with declared output types.
    pub(super) fn shares(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        let u = &self.units.units[unit];
        let library =
            u.member() && (u.kind == CrateKind::ProcMacro || u.kind == CrateKind::Lib && !u.crate_types.0.is_empty());
        !run && !self.lowering.checks(unit) && (u.test_binary() || library)
            || self.lowering.final_link(self.units, index)
    }

    /// Whether action `index` is a link that only proves that its unit links ([`Lowering::proves`]).
    fn proves(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        !run && self.lowering.proves(&self.units.units[unit])
    }

    /// The directory where action `index`, whose output directory is `dir`, writes its artifacts: the output directory,
    /// or for a link that only proves that it links, its [`PROOF`] directory.
    pub(super) fn artifact(&self, index: usize, dir: &str) -> PathBuf {
        let out = self.store.path(dir);
        match self.proves(index) {
            true => out.join(PROOF),
            false => out,
        }
    }

    /// The compiler record lists indirect files first, then one file per direct extern in argument order.
    /// An unused extern can still supply a library through another dependency.
    pub(super) fn library_change(
        &self,
        index: usize,
        recorded: &Recorded,
        consumed: &[(u32, B3)],
    ) -> Option<LibraryChange> {
        let [report] = recorded.diagnostics.as_slice() else {
            return None;
        };
        let unused = report.unused_externs()?;
        if unused.is_empty() || index >= self.lowering.package.len() || !self.plain_library(index) {
            return None;
        }
        if consumed.len() != recorded.consumed.len() {
            return None;
        }
        let units = &self.units.units;
        let inputs = &units[index].inputs;
        // A direct extern has no separate entry for an indirect use. Mark each library that another input reaches.
        let mut indirect = BitSet::new(units.len());
        for &(producer, _) in consumed {
            let library = units.get(producer as usize)?;
            if library.kind != CrateKind::Lib || library.harness || !library.crate_types.0.is_empty() {
                return None;
            }
            for &input in &library.inputs {
                match input {
                    Input::Link { unit, .. } => {
                        indirect.insert(unit);
                    }
                    Input::Run(_) => {
                        // Only search paths from another package's script reach a plain library.
                        let run = self.lowering.run_of[producer as usize]?;
                        if !self.found(run)?.search.is_empty() {
                            return None;
                        }
                    }
                    Input::File { .. } | Input::Exe(_) => return None,
                }
            }
        }
        let names = self.names.read();
        let files = consumed.iter().zip(&recorded.consumed);
        let first_direct = consumed.len().checked_sub(inputs.len())?;
        let mut required = Vec::new();
        let mut changed = Vec::new();
        for (&input, (&(producer, now), &before)) in inputs.iter().zip(files.clone().skip(first_direct)) {
            let Input::Link { name, unit } = input else {
                return None;
            };
            if producer != unit.raw() {
                return None;
            }
            if now != before && !indirect.contains(unit) {
                let alias = crate::toolchain::lower::crate_name(names.text(name));
                // Without attributes, rustc also imports `std` implicitly.
                if alias != "std" && unused.iter().any(|name| *name == alias) {
                    changed.push(alias.into_owned());
                    continue;
                }
            }
            required.push(input);
        }
        // Keep every path from the remaining externs, including inputs they share with an unused one.
        let required = self.units.closure(&required);
        for (&(producer, now), &before) in files {
            if now != before && required.contains(Id::from_raw(producer)) {
                return Some(LibraryChange::Required(producer));
            }
        }
        (!changed.is_empty()).then_some(LibraryChange::Unused(changed))
    }

    /// A tentative lookup can inspect an unused extern. Check every source file for a possible use of a changed alias.
    async fn independent(&self, cx: &mut Cx<'_>, index: usize, recorded: &Recorded) -> Result<bool, Failure> {
        let Some(LibraryChange::Unused(changed)) = self.library_change(index, recorded, &self.consumed(index)) else {
            return Ok(false);
        };
        let root = self.source(index);
        let mut seen = false;
        for (path, look, expected) in &recorded.observed.paths {
            // Recall verified each lookup. A kind or a failed read supplied no source bytes.
            match look {
                Look::Kind => continue,
                Look::Content if expected.is_none() => continue,
                Look::Content => {}
                _ => return Ok(false),
            }
            let path = trace::path(&self.root, path);
            // Without attributes or macros, only the crate root can have a name outside the usual module paths.
            // The compiler can also read host libraries, such as Windows DLLs.
            if path == root {
                seen = true;
            } else if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("rs")) {
                continue;
            }
            let Some((digest, bytes)) = cx.take_hashed(&path).await? else {
                return Ok(false);
            };
            let Ok(source) = std::str::from_utf8(&bytes) else {
                return Ok(false);
            };
            if Some(digest) != *expected || !excludes_externs(source, &changed) {
                return Ok(false);
            }
        }
        Ok(seen && self.intact(cx.runtime(), recorded).await)
    }

    /// Checks every output byte before reuse under another invocation. An unreadable tree gives no proof.
    async fn intact(&self, runtime: &rt::Context, recorded: &Recorded) -> bool {
        let (store, dir) = (self.store.clone(), recorded.dir.clone());
        runtime.blocking(0, move || store.tree(&dir).ok()).await == Some(recorded.tree)
    }

    /// The earlier result of `key` for action `index`, when its record validates and its output directory lists. A
    /// record whose directory is gone goes, because the record of a key that exists wins.
    async fn reuse(
        &mut self,
        cx: &mut Cx<'_>,
        index: usize,
        (invocation, observed): (B3, B3),
        key: B3,
        access: Access,
        proof: Option<B3>,
    ) -> Result<Option<Reused>, Failure> {
        if access == Access::Read || proof.is_some() {
            cx.get::<Digest>(&self.store.result_path(&key)).await?;
        }
        let store = self.store.clone();
        let Some(recorded) = cx
            .runtime()
            .blocking(0, move || match access {
                Access::Build => store.result(&key),
                Access::Read | Access::Cached => store.read_result(&key).ok().flatten(),
            })
            .await
        else {
            return Ok(None);
        };
        // A record from an earlier build can omit a source quoted in an expansion or suggestion.
        if !self
            .missing_sources(cx, index, &recorded.diagnostics, &recorded.observed.paths)
            .await
            .is_empty()
        {
            return Ok(None);
        }
        if recorded.dir.is_empty() {
            // The editor and agents read the facts that a failed check kept. No compile takes such a result.
            let facts = access == Access::Read && !recorded.artifacts.is_empty();
            if ((access == Access::Read || !self.draft_compile(index)) && !facts)
                || recorded.purity != Purity::Tracked
                || recorded.publication_key(&invocation, &self.workspace) != Some(key)
                || !source_errors(&recorded.diagnostics, &recorded.observed)
            {
                return Ok(None);
            }
            if !self.kept(cx, &key, &recorded, false).await? {
                return Ok(None);
            }
            if facts {
                let tree = recorded.tree;
                let done = self.done(index, (invocation, observed), recorded);
                return Ok(Some(Reused { done, key, tree }));
            }
            self.rendered(cx, index, &recorded.diagnostics, Some(&recorded.observed));
            self.rejected.insert(index);
            return Err(Vec::new());
        }
        if let Some(tree) = proof
            && (recorded.tree != tree
                || recorded.publication_key(&invocation, &self.workspace) != Some(key)
                || !self.independent(cx, index, &recorded).await?)
        {
            return Ok(None);
        }
        if self.tool == Some(index)
            && let Some((name, digest)) = recorded.artifacts.first()
        {
            let path = self.store.path(&recorded.dir).join(name);
            super::materialize::verified_tool(cx, &path, *digest).await?;
        }
        let removed = self.removed(cx, (index, &key), &recorded.dir).await?;
        if !removed && !self.kept(cx, &key, &recorded, false).await? {
            if access == Access::Build {
                let store = self.store.clone();
                cx.runtime().blocking(0, move || store.forget(&key)).await;
            }
            return Ok(None);
        }
        // A final file can be a hard link in `target/` (`sys::fs::share`). A write through the link changed the file of
        // the store, so its output goes, and the action runs again.
        if !removed && access != Access::Read && self.rewritten(cx, &recorded, false).await? {
            if access == Access::Cached {
                return Ok(None);
            }
            let (store, dir) = (self.store.clone(), self.store.path(&recorded.dir));
            let gone = dir.clone();
            let dropped = move || {
                store.forget(&key);
                crate::sys::fs::remove_protected(&gone)
            };
            // A directory that does not go names the record that goes, so the next build makes it again.
            drop(cx.runtime().blocking(0, dropped).await);
            // The check above listed the directory. A consumer whose record names it must see that it is gone.
            cx.renew::<DirEntries>(&dir).await?;
            return Ok(None);
        }
        if access != Access::Read {
            #[cfg(feature = "toolchain")]
            self.check_edits(cx, index, &recorded.diagnostics).await;
            self.rendered(cx, index, &recorded.diagnostics, Some(&recorded.observed));
        }
        let tree = recorded.tree;
        Ok(Some(Reused {
            done: self.done(index, (invocation, observed), recorded),
            key,
            tree,
        }))
    }

    /// Publish only diagnostics. Keep the claim until both records exist. The scheduler discards the failed output.
    pub(super) async fn record_errors(
        &mut self,
        runtime: &rt::Context,
        index: usize,
        miss: Miss,
        observed: Observed,
        diagnostics: Vec<Reported>,
        duration: u64,
    ) -> Result<(), Failed> {
        if !source_errors(&diagnostics, &observed) {
            return Ok(());
        }
        let store = self.store.clone();
        // The output goes after the record, so the facts of a check go into a blob that the record names.
        let out = self.keeps_facts(index).then(|| self.artifact(index, &miss.dir));
        let write = move || -> std::io::Result<_> {
            let _claim = miss.claim;
            let operation = &miss.operation;
            let key = store::key(&miss.invocation, &observed.digest());
            let sets = (miss.sets, observed.path_set());
            let index = operation.observe(&store, &miss.invocation, sets, &miss.lines)?;
            let mut written: Vec<_> = index.into_iter().collect();
            let mut artifacts = Vec::new();
            if let Some(file) = out.as_deref().and_then(Collected::find) {
                let (digest, path) = operation.blob(&store, &mut std::fs::File::open(&file).at(&file)?)?;
                artifacts.push((
                    file.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    digest,
                ));
                written.push(path);
            }
            let record = Recorded {
                diagnostics,
                artifacts,
                consumed: miss.consumed,
                runs: miss.runs,
                ..Recorded::without_output(operation, observed, Purity::Tracked, duration)
            };
            let (_, path) = operation.record(&store, (&key, &miss.invocation), record)?;
            written.push(path);
            Ok(written)
        };
        let written = runtime
            .blocking(0, write)
            .await
            .map_err(|error| vec![store_error(&error)])?;
        self.written.extend(written);
        Ok(())
    }

    /// The result of action `index` that `recorded` holds, for its invocation and its observed digests. A record in the
    /// store holds a tracked run, so only a run of this build can be impure. The diagnostics of a compile-fail case are
    /// its outcome, which its run unit compares, so the build gives none of them.
    pub(super) fn done(&mut self, index: usize, (invocation, observed): (B3, B3), recorded: Recorded) -> Done {
        let (unit, run) = self.identity(index);
        let ui = self.ui(index);
        if let Some(team) = &mut self.team
            && index < team.unverified.len()
        {
            team.unverified[index] = matches!(recorded.purity, Purity::ToolBound | Purity::Impure(_))
                || self
                    .dependencies
                    .get(index)
                    .iter()
                    .any(|need| team.unverified[need.action as usize]);
        }
        let diagnostics = !ui && recorded.diagnostics.iter().any(Reported::renders);
        let rejected = diagnostics && recorded.diagnostics.iter().any(Reported::is_error);
        let withheld = self.withheld(index, &recorded.observed.env);
        if ui {
            self.cases.insert(index, recorded.diagnostics);
        }
        Done {
            invocation,
            observed,
            withheld,
            unit,
            run,
            place: self.place(index),
            dir: recorded.dir,
            artifacts: recorded.artifacts,
            shared: recorded.shared,
            diagnostics,
            rejected,
            found: recorded.found.map(Arc::new),
            duration: recorded.duration,
            front: recorded.front,
            impure: match recorded.purity {
                Purity::Impure(reason) => Some(reason),
                Purity::Tracked | Purity::ToolBound | Purity::Local(_) => None,
            },
        }
    }

    /// Whether a file of `recorded` that a path in `target/` can share changed after its seal
    /// ([`Rewritten`](crate::engine::inputs::Rewritten)). `ran` holds after the run of the action, which made each file
    /// again, so each one takes its stat again.
    pub(super) async fn rewritten(&self, cx: &mut Cx<'_>, recorded: &Recorded, ran: bool) -> Result<bool, Failure> {
        let dir = self.store.path(&recorded.dir);
        let mut rewritten = false;
        for (name, sealed) in &recorded.shared {
            let key = (dir.join(name), *sealed);
            rewritten |= match ran {
                true => *cx.renew::<crate::engine::inputs::Rewritten>(&key).await?,
                false => *cx.get::<crate::engine::inputs::Rewritten>(&key).await?,
            };
        }
        Ok(rewritten)
    }

    /// Whether a sweep of a CI store removed `dir`, the output directory of the test program `index`, and no case needs
    /// the program ([`super::programs()`]). `key` is that of its result. The outcome then holds only in this command,
    /// because a case of the next one can need the program.
    async fn removed(&mut self, cx: &mut Cx<'_>, (index, key): (usize, &B3), dir: &str) -> Result<bool, Failure> {
        let test = self.units.units.get(index).is_some_and(crate::plan::Unit::test_binary);
        let dir = self.store.path(dir);
        if !self.sparing
            || !test
            || self.spared.get(&index) == Some(&None)
            || cx.get::<DirEntries>(&dir).await?.is_some()
        {
            return Ok(false);
        }
        let (store, key) = (self.store.clone(), key.to_string());
        let note = cx
            .runtime()
            .blocking(0, move || store.note(store::Notes::Program, &key));
        let Some(digest) = note.await.and_then(|note| note.try_into().ok()) else {
            return Ok(false);
        };
        self.spared.insert(index, Some(B3::from_bytes(digest)));
        cx.get::<Drift>(&dir).await?;
        Ok(true)
    }

    /// The digest of the content of the test program `unit`, when a sweep removed it and no case needs it.
    pub(super) fn removed_program(&self, unit: usize) -> Option<B3> {
        self.spared.get(&unit).copied().flatten()
    }

    /// Reads `recorded` for `key` as outcome inputs: the output directory, each other one that the record names, and
    /// the record when it holds diagnostics. The state of the workspace roots each one in a sweep
    /// (`Engine::watched`). Gives whether each directory lists. `ran`
    /// holds after the run of the action, which can make again a directory that this build read before.
    pub(super) async fn kept(
        &self,
        cx: &mut Cx<'_>,
        key: &B3,
        recorded: &Recorded,
        ran: bool,
    ) -> Result<bool, Failure> {
        if !recorded.dir.is_empty() {
            let dir = self.store.path(&recorded.dir);
            let listed = match ran {
                true => cx.renew::<DirEntries>(&dir).await?,
                false => cx.get::<DirEntries>(&dir).await?,
            };
            if listed.is_none() {
                return Ok(false);
            }
        }
        for run in &recorded.runs {
            if cx.get::<DirEntries>(&self.store.path(run)).await?.is_none() {
                return Ok(false);
            }
        }
        // A missing record leaves a warm result unverified. A revocation invalidates it in every worktree.
        cx.get::<Written>(&self.store.revoked_path(key)).await?;
        if recorded.diagnostics.iter().any(Reported::renders) {
            cx.get::<Digest>(&self.store.result_path(key)).await?;
        }
        Ok(true)
    }

    /// The digest of the file `name` that action `index` wrote: an artifact of its result, or its released metadata. A
    /// consumer of a run keys its whole tree, for each name.
    fn output(&self, index: usize, name: &str) -> Option<B3> {
        match (&self.done[index], &self.released[index]) {
            (Some(done), _) if done.found.is_some() => done.artifacts.first().map(|&(_, digest)| digest),
            (Some(done), _) => (done.artifacts.iter()).find_map(|(file, digest)| (file == name).then_some(*digest)),
            (None, Some(released)) => (released.name == name).then_some(released.digest),
            (None, None) => None,
        }
    }

    /// The output directory of action `index`, relative to the store: that of its result, or else that in which it
    /// runs and released its metadata.
    pub(super) fn dir(&self, index: usize) -> Option<&str> {
        let done = self.done[index].as_ref().map(|done| done.dir.as_str());
        done.or_else(|| self.released[index].as_ref().map(|released| released.dir.as_str()))
    }

    /// The root source file of the unit of action `index`.
    pub(super) fn source(&self, index: usize) -> PathBuf {
        let unit = self.lowering.unit(index).0;
        let names = self.names.read();
        self.package_dir(unit, &names)
            .join(names.text(self.units.units[unit].path))
    }

    /// `OUT_DIR` of the run of action `run`, whose output directory is `dir`. It has the spelling
    /// that the run gets ([`Resolved::text`]).
    pub(super) fn out_dir(&self, names: &Interner, run: usize, dir: &Path) -> PathBuf {
        let (mut out, action) = (dir.as_os_str().to_owned(), u32::try_from(run).unwrap_or(u32::MAX));
        let below = |parts: &[&str]| out.push(&*native(&parts.concat()));
        self.lowering.out_dir(self.units, names, action, below);
        PathBuf::from(out)
    }

    /// The directory of the package of the unit `unit`: in the root, or a tree of the store. After a run
    /// of its build script that changed its private copy of the package, it is that copy. The lowering owns its
    /// place.
    pub(super) fn package_dir(&self, unit: usize, names: &Interner) -> PathBuf {
        let copy = self.lowering.copy(unit, |run| self.found(run));
        self.package_at(names, unit, copy, Path::new(""))
    }

    /// The directory of the package of the unit `unit`, or with `copy` its private copy in the output directory that
    /// `copy` names.
    pub(super) fn package_at(&self, names: &Interner, unit: usize, copy: Option<Symbol>, out: &Path) -> PathBuf {
        let (place, below) = crate::toolchain::lower::package_dir(names, &self.units.units[unit], copy);
        PathBuf::from(self.path((names, unit), place, (&self.store, out), None, &below.concat()))
    }

    /// A local documentation step can need a new render even when the store has its record.
    pub(super) fn local_doc(&self, index: usize) -> bool {
        let step = index
            .checked_sub(self.lowering.len())
            .and_then(|at| self.lowering.steps.get(at));
        step.is_some_and(|step| !step.shared)
    }

    /// A local step writes the doc directory, so its trace omits that directory and its contents.
    fn skipped(&self, index: usize) -> Option<PathBuf> {
        self.local_doc(index).then(|| self.doc_dir())
    }

    /// Whether action `index` runs the code of others, which takes a write rule ([`Exec::writes`]): a build script of a
    /// dependency, or a compile that loads a proc macro. A build script of the workspace is the code of its user, and a
    /// compile with no proc macro runs only the toolchain, so neither pays the rule at each start.
    pub(super) fn others(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        match run {
            true => crate::toolchain::lower::base(&self.units.units[unit]) == Symbol::Store,
            false => self.lowering.expands[unit],
        }
    }

    /// The directories that each process of an action of the unit `unit` in `miss` may write below
    /// ([`ProcessSpec::writes`]): the output directory, the incremental slot of a compile, the temporary directory and
    /// the reports of the operation, the private directory of the machine admission, and the devices. So no process
    /// writes the store beside them, also through a link. A unit of the workspace also writes the workspace, but no
    /// store below it ([`super::home::beside`]).
    fn writes(&self, unit: usize, miss: &Miss) -> Vec<PathBuf> {
        let (each, workspace) = self.writable.get_or_init(|| {
            let mut each: Vec<PathBuf> = crate::sys::rt::process_namespace().into_iter().collect();
            if cfg!(unix) {
                each.push(PathBuf::from("/dev"));
            }
            let [root, store] = [&self.root, self.store.root()]
                .map(|dir| crate::sys::fs::real(dir).unwrap_or_else(|_| dir.to_path_buf()));
            (each, super::home::beside(&root, &[store]))
        });
        let mut writes = vec![
            self.store.path(&miss.dir),
            miss.operation.temporary(),
            miss.operation.reports(),
        ];
        writes.extend(miss.slot.as_ref().map(|slot| slot.state.clone()));
        writes.extend_from_slice(each);
        if crate::toolchain::lower::base(&self.units.units[unit]) == Symbol::Root {
            writes.extend_from_slice(workspace);
        }
        writes
    }

    /// Gives a process of `miss` with the write rule `writes` a cache of `xcrun` of its own in `env`
    /// ([`crate::toolchain::XCRUN_DB`]), in a new directory that the rule then lets it write. The rule refuses it the cache
    /// of the user, which `xcrun` reports as an error. The new cache is a link to that one, so `xcrun` reads the answers
    /// there. To add an answer, `xcrun` puts a file in the place of the link.
    #[cfg(target_os = "macos")]
    fn xcrun_cache(miss: &Miss, mut writes: Vec<PathBuf>, env: &mut Vec<(OsString, OsString)>) -> Vec<PathBuf> {
        use crate::toolchain::XCRUN_DB;
        if !writes.is_empty()
            && let Some(user) = rt::user_temporary()
        {
            let dir = miss.operation.file("xcrun");
            let cache = dir.join(XCRUN_DB);
            let made = std::fs::create_dir(&dir);
            // With no link, `xcrun` starts an empty cache.
            drop(made.and_then(|()| std::os::unix::fs::symlink(user.join(XCRUN_DB), &cache)));
            env.push((XCRUN_DB.into(), cache.into_os_string()));
            writes.push(dir);
        }
        writes
    }

    /// The directories that the host keeps read-only to action `index` ([`ProcessSpec::keeps`]): the saved workspace
    /// of a draft, for the code of its user. A host that cannot keep the workspace starts no such code
    /// ([`process::protects_saved_files`]). The write rule of Windows keeps only the store, so there a rename check keeps
    /// the workspace from each action. The rule of Linux names each directory that an action writes, so it needs none.
    fn keeps(&self, index: usize) -> Vec<PathBuf> {
        match &self.candidate {
            Some(view)
                if cfg!(windows) && view.rename.is_some() || !self.others(index) && process::protects_saved_files() =>
            {
                vec![view.saved.clone()]
            }
            _ => Vec::new(),
        }
    }

    /// Whether compile or doc step `index` has the `OUT_DIR` that its build script left, and can run a proc macro. When the
    /// macro writes there, the compile or the step starts again ([`Exec::own`]).
    pub(super) fn shares_out_dir(&self, index: usize) -> bool {
        let (unit, run) = self.lowering.unit(index);
        !run && self.lowering.expands[unit] && self.lowering.run_of[unit].is_some() && !self.own.contains(&index)
    }

    /// The write rule of action or doc step `index` in `miss`, which has a trace: `writes` ([`Exec::writes`]) and `keeps`
    /// ([`Exec::keeps`]). The rule of Windows keeps only the store.
    fn rule(&self, index: usize, miss: &Miss, writes: &[PathBuf], keeps: &[PathBuf]) -> Option<Rule> {
        Some(Rule {
            script: self.lowering.unit(index).1,
            trace: miss.trace.clone()?,
            writes: writes.to_vec(),
            kept: match cfg!(windows) {
                true => vec![self.store.root().to_path_buf()],
                false => keeps.to_vec(),
            },
            shares: self.shares_out_dir(index),
        })
    }

    /// The note of the failure of action `index`, whose write the kernel refused for its write rule at each path of
    /// `refused` ([`Ran::refused`]): the paths, and what the rule lets the action write. `None` with no path. The note of
    /// a compile follows the name of its crate.
    pub(super) fn refusal(&self, index: usize, refused: &[PathBuf]) -> Option<String> {
        let paths: Vec<String> = refused
            .iter()
            .map(|path| format!("`{}`", resolved(path).display()))
            .collect();
        if paths.is_empty() {
            return None;
        }
        let paths = paths.join(", ");
        let (unit, run) = self.lowering.unit(index);
        let member = crate::toolchain::lower::base(&self.units.units[unit]) == Symbol::Root;
        // The rule of Windows keeps only the store ([`ProcessSpec::writes`]).
        let rule = match (run, member, cfg!(windows)) {
            (true, _, false) => {
                "a build script of a dependency writes only its package, `OUT_DIR`, and its temporary directory"
            }
            (true, _, true) => {
                "in the store, a build script of a dependency writes only its package, `OUT_DIR`, and its temporary \
                 directory"
            }
            (false, true, false) => {
                "such a compile writes only the workspace outside the store, its output directory, and its temporary \
                 directory"
            }
            (false, false, false) => {
                "such a compile of a dependency writes only its output directory and its temporary directory"
            }
            (false, _, true) => {
                "in the store, such a compile writes only its output directory and its temporary directory"
            }
        };
        Some(match run {
            true => format!("the write rule refused its write of {paths}: {rule}"),
            false => format!("loads a proc macro, and the write rule refused its write of {paths}: {rule}"),
        })
    }

    /// What the private copy of the package of the run of action `index` needs.
    /// It gives the tree of the store that holds the package, then the directory of the package in that tree.
    /// Last is the place of the copy in `out`, the output directory of the run.
    pub(super) fn copy(&self, index: usize, out: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let unit = self.lowering.unit(index).0;
        let names = self.names.read();
        let dir = names.text(self.units.units[unit].dir);
        let tree = self.store.path(store::git_tree_of(dir).unwrap_or(dir));
        let package = self.package_at(&names, unit, None, out);
        (tree, package, self.package_at(&names, unit, Some(Symbol::Out), out))
    }

    /// The copy of the `OUT_DIR` of `unit` below `place` for a process whose proc macro writes there ([`Exec::own`]).
    /// `None` for a package with no build script.
    fn own_out_dir(&self, names: &Interner, unit: usize, place: &Path) -> Option<process::Own> {
        let run = self.lowering.run_of[unit]? as usize;
        let top = self.store.path(self.dir(run)?);
        let [from, to] = [&top, place].map(|top| self.out_dir(names, run, top));
        Some(process::Own { top, from, to })
    }

    /// Whether a path of `refused` is in the `OUT_DIR` that the build script of action or doc step `index` left.
    pub(super) fn writes_out_dir(&self, index: usize, refused: &[PathBuf]) -> bool {
        let own = self.own_out_dir(&self.names.read(), self.lowering.unit(index).0, Path::new(""));
        own.and_then(|own| crate::sys::fs::real(&own.from).ok())
            .is_some_and(|left| refused.iter().any(|path| resolved(path).starts_with(&left)))
    }

    /// The ID of the unit of action `index`, and whether the action runs its build script.
    pub(super) fn identity(&self, index: usize) -> (B3, bool) {
        let (unit, run) = self.lowering.unit(index);
        (self.units.units[unit].id, run)
    }

    /// Sets the memory demand and the unit of work of node `index` before the machine grants it a slot. `miss` is the
    /// action that waits, not a test.
    pub(super) fn admission(&self, index: usize, miss: Option<&Miss>, demand: &mut crate::format::admission::Demand) {
        let work = match self.runs(index) {
            Runs::Test(test) => {
                demand.unit = Some(self.scheduled[test].admission);
                return;
            }
            Runs::Action if index >= self.units.units.len() => Work::Script,
            Runs::Action if self.lowering.checks(index) => Work::Check,
            Runs::Action if self.lowering.listing(self.units, index).is_some() => Work::Link,
            Runs::Action => Work::Compile,
            Runs::Doc(_) => Work::Doc,
        };
        let bytes = match work {
            // Windows charges each whole copy-on-write view against the commit limit.
            Work::Check | Work::Compile | Work::Link if cfg!(windows) => self.mapped(index),
            // On Unix the input bytes estimate the working set. An estimate above capacity runs alone.
            Work::Link => self.mapped(index).min(rt::capacity().unwrap_or(u64::MAX)),
            _ => 0,
        };
        // A Linux fuzz link combines instrumented code and the sanitizer runtime. Reserve its measured working set
        // before the machine starts it. GNU ld on the other Linux architectures needs the larger allowance.
        let unit = self.lowering.unit(index).0;
        let bytes = if cfg!(target_os = "linux")
            && matches!(work, Work::Link | Work::Compile)
            && self.units.units[unit].kind == CrateKind::Fuzz
        {
            bytes
                .max(if cfg!(target_arch = "x86_64") { 3 << 30 } else { 4 << 30 })
                .min(rt::capacity().unwrap_or(u64::MAX))
        } else {
            bytes
        };
        demand.memory = demand.memory.max(bytes);
        let place = miss.and_then(|miss| miss.place.as_ref());
        let incremental = place.is_some_and(|(unit, plan, start)| {
            *start != store::SlotStart::Fresh && self.store.has_slot(unit, plan.mode)
        });
        let key = self.memory_key(index, incremental);
        demand.unit = Some(crate::format::admission::Unit { key, work });
    }

    /// Keep the memory peaks of compiles that reuse state separate from those that start fresh.
    pub(super) fn memory_key(&self, index: usize, incremental: bool) -> B3 {
        let key = self.identity(index).0;
        if !incremental {
            return key;
        }
        let mut warm = Encoder::new(Domain::Fingerprint);
        warm.str("incremental");
        warm.digest(&key);
        warm.finish()
    }

    /// The process of action `index` in the directory of `miss`, and its argument file, when its arguments fit one.
    /// It holds `token`, and takes more from the jobserver that `makeflags` names. Each message of rustc
    /// goes to `heard`. The process stops once `stop` wakes it.
    pub(super) fn start<'r>(
        &self,
        (runtime, heard, stop): (&'r rt::Context, &'r Heard, &'r Stop),
        index: usize,
        miss: &mut Miss,
        token: Token,
        makeflags: &str,
    ) -> impl Future<Output = Ran> + use<'r> {
        if let Some(trace) = runtime.trace() {
            trace.span("execution", "attempt", trace.now(), |args| {
                args.key("action");
                args.u64(u64::try_from(index).unwrap_or(u64::MAX));
                args.key("invocation");
                args.string(miss.invocation.hex().digits(64));
                args.key("directory");
                args.string(&miss.dir);
            });
        }
        // An incremental compile writes through the link of its slot, where it has one.
        let slot = miss.slot.as_deref();
        let out = (slot.and_then(|slot| slot.out.clone())).unwrap_or_else(|| self.store.path(&miss.dir));
        #[cfg(target_os = "macos")]
        let fallback = crate::sys::process::program().is_none()
            || self.xcode.is_none()
            || slot.is_none_or(|slot| slot.out.is_none());
        #[cfg(target_os = "macos")]
        let out = if fallback
            && self.lowering.macos(&self.units.units[self.lowering.unit(index).0])
            && self.lowering.listing(self.units, index) == Some(crate::toolchain::lower::Listing::Traced)
        {
            self.store.path(&miss.dir)
        } else {
            out
        };
        let ((unit, run), traced, asks) = (self.lowering.unit(index), self.traced(index), self.asks(index));
        // The compiler policy names physical paths. Script directives must retain the store spelling of OUT_DIR.
        #[cfg(target_os = "macos")]
        let out = if miss.team.as_ref().is_some_and(|team| !team.traced) {
            std::fs::canonicalize(&out).unwrap_or(out)
        } else {
            out
        };
        // `xcode_vars`, `traced`, and `asks` read the names themselves, so they run before this guard.
        let tools = self.xcode_vars(index).into_iter();
        let observe_loader = self.observed_backend(&self.names.read(), index).is_some();
        let names = self.names.read();
        let relative_out = miss.relative_out.as_deref().filter(|_| miss.team.is_none());
        // Rustc hashes its working-directory flag. Preserve it even when the workspace has no output link.
        // A relative path lets the debug output match its own remap inside the workspace.
        let debug_output = slot.is_some()
            && (self.lowering.splits(self.units, &names, unit)
                || cfg!(windows) && self.lowering.msvc_debug(self.units, unit));
        let compiler_out = match relative_out {
            Some(link) => link,
            None if debug_output => out.strip_prefix(&self.root).unwrap_or(&out),
            None => &out,
        };
        let mut resolved = self.resolved((&names, unit), (compiler_out, slot), self.started(index));
        match miss.copy.is_some() {
            true => (self.lowering).lower_copy(self.units, &names, index, &mut resolved),
            false => self
                .lowering
                .lower_with(self.units, &names, index, self.test_library(index), &mut resolved),
        }
        let Resolved {
            program,
            dir,
            mut args,
            mut env,
            ..
        } = resolved;
        // When rust-src is installed, rustc resolves the absolute path of inlined source before writing debug data.
        let u = &self.units.units[unit];
        let library = self.library_prefix(index, &names);
        if !run && (library.is_some() || self.units.codegen[u.codegen.index()].debug != "none") {
            args.extend_from_slice(&self.compiler(unit).library_maps);
        }
        // rustc records the physical working directory even when the store has an alias.
        if !run
            && crate::toolchain::lower::base(u) == Symbol::Store
            && let Ok(real) = crate::sys::fs::real(&dir)
            && real != dir
        {
            let mut remap = OsString::from("--remap-path-prefix=");
            remap.push(real);
            remap.push(format!("={}-{}", names.text(u.package), self.lowering.version(unit)));
            args.push(remap);
        }
        let skipped = relative_out.map(|path| self.root.join(path));
        #[cfg(target_os = "macos")]
        let linker = self.mac_linker(index, miss, &names, &mut env);
        #[cfg(windows)]
        let msvc = self.msvc_linker(index, &names, &out, skipped.as_deref(), &mut env);
        let archive = self.rust_archive(
            index,
            &names,
            &out,
            #[cfg(target_os = "macos")]
            (miss, runtime.buffers()),
        );
        #[cfg(target_os = "macos")]
        if fallback && let Some(slot) = slot {
            let mut option = OsString::from("linker=");
            option.push(slot.dir.with_extension("link"));
            let private = [OsString::from("-C"), option];
            if let Some(at) = args.windows(2).position(|pair| pair == private) {
                args.drain(at..at + 2);
            }
        }
        #[cfg(target_os = "macos")]
        let bundle_info =
            if self.lowering.macos(&self.units.units[unit]) && self.lowering.listing(self.units, index).is_some() {
                super::link::debug_tool_path(self.xcode.as_ref(), &mut env);
                Some(self.store.path(&miss.dir).join("Info.plist"))
            } else {
                None
            };
        let clang = self.linker(index, &names, &mut args);
        let (mut metadata, ahead) = clang
            .filter(|_| traced && u.harness && self.lowering.tests && !self.reading_linker.replace(true))
            .and_then(|clang| {
                // Rustc reports unused externs even on a type error. It emits the empty metadata of a test
                // binary after type checking. Rustc also needs permission to create a directory beside it.
                let file = miss.operation.temporary().join(format!("{index}.rmeta"));
                let path = file.to_str()?.to_owned();
                // A comma starts another output in --emit.
                if path.contains(',') {
                    return None;
                }
                args.push(format!("--emit=metadata={path}").into());
                let (send, receive) = rt::channel();
                Some((
                    (send, path),
                    (receive, clang.to_owned(), self.store.root().join(fs::DIGEST_NOTES)),
                ))
            })
            .unzip();
        env.extend(tools.filter_map(|(name, path)| Some((name.into(), path?.into_os_string()))));
        env.extend(["CARGO_MAKEFLAGS", "MAKEFLAGS"].map(|name| (name.into(), OsString::from(makeflags))));
        // The copy stays with the result, because its program can read a file by the path of `env!("OUT_DIR")`.
        let place = self.store.path(&miss.dir).join(OWN);
        let own = (self
            .own
            .contains(&index)
            .then(|| self.own_out_dir(&names, unit, &place)))
        .flatten();
        // The prefix of versioned names covers the copy too, and rustc drops an incremental session whose prefixes change.
        if own.is_some() && self.lowering.versioned_run(unit).is_none() {
            let mut remap = OsString::from("--remap-path-prefix=");
            remap.push(place);
            remap.push("=target");
            args.push(remap);
        }
        if run && let Some((_, path)) = env.iter_mut().find(|(name, _)| name == "PATH") {
            *path = super::materialize::search(self.compiler(unit).tools(), path);
        }
        // The debug data of C code names no output directory, because each run gets another one. A compiler takes the last
        // prefix that matches, so these prefixes come after that of the store.
        if run && let Some((_, remap)) = env.iter_mut().find(|(name, _)| name == "CARGO_TRIM_PATHS_REMAP") {
            let needs = self.dependencies.get(index).iter();
            let runs = needs.filter(|need| need.artifact == Artifact::Run);
            let dirs = runs.filter_map(|need| self.dir(need.action as usize));
            for dir in dirs.chain([&*miss.dir]) {
                remap.push(if cfg!(windows) { ";" } else { ":" });
                remap.push(self.store.path(dir).join(""));
                remap.push("=");
            }
        }
        env.extend(miss.declared.iter().map(|(name, value)| (name.into(), value.clone())));
        let homes = self.homes(index, miss, &mut env);
        self.loader(index, &mut env);
        if observe_loader {
            // Only rustc loads the backend. Rustc reports loader logs from the linker as warnings.
            if cfg!(target_os = "macos") {
                env.extend([
                    ("DYLD_PRINT_SEARCHING".into(), "1".into()),
                    ("DYLD_PRINT_LIBRARIES".into(), "1".into()),
                ]);
            } else {
                env.push(("LD_DEBUG".into(), "libs,files".into()));
            }
        }
        // The private copy of the package of a run, whose each write the trace holds.
        let source = miss
            .copy
            .map(|_| self.package_at(&names, unit, Some(Symbol::Out), &out));
        // Build-time code receives action facts. subrosa `$CARGO` answers from operation facts and writes to the action
        // report. No key holds these paths. The key holds each fact of the file and the identity of the toolchain.
        let facts = asks.then(|| {
            let path = miss.operation.dir().join(format!("{index}.facts"));
            env.push((CARGO_REPORT.into(), run::cargo_report(miss, index).into_os_string()));
            env.push((
                TOOLCHAIN_CARGO.into(),
                self.compiler(unit).tool("cargo").into_os_string(),
            ));
            env.push((BUILD_FACTS.into(), path.clone().into_os_string()));
            // The package of a run on its private copy is that copy, which no result names yet.
            let dir = |at| match (&source, at == unit) {
                (Some(copy), true) => copy.clone(),
                _ => self.package_dir(at, &names),
            };
            let facts = (self.lowering).build_facts(self.units, &names, index, (self.root.as_path(), &dir));
            (path, facts)
        });
        // A build script gets `OUT_DIR` at the depth that Cargo gives it, below a cache directory tag. So a script that
        // walks up from `OUT_DIR`, or to the nearest tag, stays in the output directory of its run.
        let made = run.then(|| (out.clone(), self.out_dir(&names, index, &out)));
        // rustc writes the dep-info file before it makes its output directory.
        let proof = miss.proof.then(|| out.join(PROOF));
        // A case of a `ui` crate builds in the project of trybuild, which its `CARGO_MANIFEST_DIR` names.
        let project = (!run && self.units.units[unit].set.is_some()).then(|| self.project(&names, unit));
        let writes = match self.others(index) || self.candidate.is_some() {
            true => self.writes(unit, miss),
            false => Vec::new(),
        };
        let mut keeps = self.keeps(index);
        if let Some((source, _)) = slot.and_then(|slot| slot.inputs.as_ref()) {
            // A rule with a kept directory changes the scope of a write grant. Only an ordinary compiler borrows.
            assert!(writes.is_empty() && keeps.is_empty());
            keeps.push(source.clone());
        }
        // Each process of a traced run writes its record under a new prefix. No key holds the variables.
        miss.trace = None;
        let observer = if let trace::Tracing::Ready(Some(tracer)) = &self.tracer
            && traced
        {
            let prefix = miss.operation.report("");
            env.retain(|(name, _)| name.to_str().is_none_or(|name| !trace::temporary(name)));
            env.extend(trace::temporaries(&miss.operation.temporary()));
            let mut observation = tracer.observation(&prefix, (source.as_deref(), skipped.as_deref(), None), None);
            let settings = &mut observation.settings;
            if observe_loader {
                settings.push(("SUBROSA_TRACE_LOADER".into(), "1".into()));
            }
            if let Some(id) = self.candidate.as_ref().and_then(|view| view.source_identity()) {
                settings.push(("SUBROSA_TRACE_DOCUMENT".into(), id.to_string().into()));
            }
            #[cfg(unix)]
            if run && let Some((private, _)) = self.candidate.as_ref().and_then(|view| view.document.as_ref()) {
                settings.push(("SUBROSA_TRACE_DRAFT".into(), private.as_os_str().to_owned()));
            }
            if let Some(served) = self.served(miss) {
                let mut serve = self.root.clone().into_os_string();
                serve.push("\n");
                serve.push(served);
                settings.push(("SUBROSA_TRACE_SERVE".into(), serve));
            }
            #[cfg(windows)]
            if !keeps.is_empty() {
                settings.push(("SUBROSA_TRACE_KEEP".into(), trace::rule(&keeps, &writes)));
            }
            let mut lacked: String = (miss.lacked.iter().filter(|name| !holds(&env, name)))
                .flat_map(|name| [name, "\n"])
                .collect();
            // With more names than the tracer takes, the run goes to its end before it starts again. No later record shows
            // a program that asks for no name, so the first name, [`trace::TABLE`], stays.
            if lacked.len() >= LACKED {
                lacked.truncate(if lacked.starts_with(trace::TABLE) {
                    trace::TABLE.len() + 1
                } else {
                    0
                });
            }
            if !lacked.is_empty() {
                settings.push(("SUBROSA_TRACE_LACKED".into(), lacked.into()));
            }
            if run && !self.others(index) {
                self.scripts.borrow_mut().push(prefix.clone());
            }
            // A C file of a package of the store never changes, and it compiles in the time that its note costs. A draft
            // keeps no result, and a second run proves the first one.
            if let Some((_, own)) = &made {
                // An empty setting still identifies a script. Its linked tools cannot request session variables.
                let mut programs = OsString::new();
                if self.candidate.is_none() {
                    let package = self.package_at(&names, unit, None, &out);
                    let dir = super::programs::notes(&self.store.path(""), &package, &env);
                    let kept = self
                        .before
                        .get(&self.identity(index))
                        .map_or_else(|| dir.join("latest"), |&result| super::programs::records(&dir, result));
                    // Verification needs the same compiler observations. It reads and saves no compiler record.
                    let verify = self.again.contains_key(&index);
                    let reports = miss.operation.reports();
                    let new = if verify {
                        reports.join(super::verify::AGAIN)
                    } else {
                        super::programs::pending(&reports, index, self.spent.contains_key(&index))
                    };
                    let member = self.units.units[unit].member();
                    if let Some(value) = super::programs::settings(member, [own, &kept, &new], tracer.parts()) {
                        programs = value;
                        miss.programs = (!verify).then_some([new, dir]);
                    }
                }
                settings.push(("SUBROSA_TRACE_PROGRAMS".into(), programs));
            }
            miss.trace = Some(prefix);
            Some(observation)
        } else {
            None
        };
        #[cfg(windows)]
        let draft = self
            .candidate
            .as_ref()
            .filter(|_| !run && program == self.compiler(unit).rustc && miss.trace.is_some())
            .and_then(|view| {
                view.project(
                    &self
                        .package_dir(unit, &names)
                        .join(names.text(self.units.units[unit].path)),
                )
            });
        #[cfg(windows)]
        {
            miss.draft = draft.clone();
        }
        let candidate = match (&self.candidate, &miss.trace, &self.tracer) {
            (Some(saved), Some(prefix), trace::Tracing::Ready(Some(tracer))) => Some((
                saved.clone(),
                prefix.clone(),
                Arc::clone(tracer),
                self.root.clone(),
                (self.served(miss).cloned(), self.known_backend(&names, index)),
            )),
            _ => None,
        };
        // A process that no tracer enters takes the private temporary directory too, which its rule lets it write. So
        // does a traced action of a build with no tracer, such as one that only an outer run traces.
        if miss.trace.is_none() {
            env.retain(|(name, _)| name.to_str().is_none_or(|name| !trace::temporary(name)));
            env.extend(trace::temporaries(&miss.operation.temporary()));
        }
        #[cfg(target_os = "macos")]
        let writes = Self::xcrun_cache(miss, writes, &mut env);
        if !writes.is_empty() && !process::contains() {
            self.unruled.set(true);
        }
        let candidate = candidate.map(|candidate| (candidate, writes.clone()));
        // A compile-fail case fails by its contract, so it reads no trace for that.
        let rule = (self.rule(index, miss, &writes, &keeps)).filter(|_| !self.ui(index) && (run || !writes.is_empty()));
        if let Some(rule) = rule.as_ref().filter(|_| run && self.others(index)) {
            miss.rule = (rule.writes.clone(), rule.kept.clone());
        }
        let output = miss
            .slot
            .as_ref()
            .map(|slot| Box::new((Arc::clone(slot), Arc::clone(&miss.operation))) as Box<dyn Send>);
        #[cfg(windows)]
        let writes = {
            let mut writes = writes;
            // The token uses the stable slot identity. A refused write names the private path of this attempt.
            if let Some(slot) = &miss.slot
                && let Some(path) = writes.iter_mut().find(|path| **path == slot.state)
            {
                path.clone_from(&slot.dir);
            }
            writes
        };
        let mut spec = ProcessSpec {
            // rustc writes each message to its standard error, so only a build script needs its standard output.
            stdout: run,
            writes,
            keeps,
            own,
            ..ProcessSpec::new(program, args, env, dir)
        };
        spec.observation = observer;
        let confinement = miss.team.as_ref().filter(|team| !team.traced).map(|build| {
            // rustc lists the directory of each library to find the ones that it links in turn.
            let mut inputs = Vec::new();
            for dep in &self.units.libraries(unit) {
                let at = dep.index();
                if let Some(done) = &self.done[at] {
                    let dir = self.store.path(&done.dir);
                    inputs.extend(done.artifacts.iter().map(|(name, _)| dir.join(name)));
                    inputs.push(dir);
                } else if let Some(released) = &self.released[at] {
                    let dir = self.store.path(&released.dir);
                    inputs.extend([dir.join(&released.name), dir]);
                }
            }
            let generated = self.own_out_dir(&names, unit, Path::new("")).map(|own| own.from);
            let mut strict = spec.clone();
            #[cfg(target_os = "macos")]
            if self.units.units[unit].kind == CrateKind::ProcMacro {
                // The default install name is the absolute output path of the producer.
                self.lowering.file(self.units, &names, unit, false, |parts| {
                    strict.args.push("-Clink-arg=-install_name".into());
                    strict.args.push(format!("-Clink-arg=@rpath{}", parts.concat()).into());
                });
            }
            let policy = build
                .confine(
                    &mut strict,
                    (self.store.root(), &self.compiler(unit).sysroot, library),
                    &out,
                    (inputs, generated),
                    &miss.operation,
                )
                .map(|file| (strict, file));
            (
                policy,
                (build.unit.clone(), Arc::clone(&build.portable)),
                self.store.clone(),
                miss.dir.clone(),
            )
        });
        let file = (!run).then(|| argument_file(&miss.operation, &mut spec.args)).flatten();
        let started = miss.started.time;
        async move {
            let ended = async {
                #[cfg(target_os = "macos")]
                if let Some((source, link)) = linker {
                    runtime
                        .blocking(0, move || crate::sys::fs::relink(&source, &link, false))
                        .await?;
                }
                if let Some((path, text)) = facts {
                    runtime.blocking(text.len(), move || std::fs::write(path, text)).await?;
                }
                if let Some((top, out_dir)) = made {
                    // The output directory is new and empty, so each directory from it down to `OUT_DIR` is new.
                    let make = move || {
                        let mut dirs: Vec<&Path> = out_dir.ancestors().take_while(|dir| *dir != top).collect();
                        dirs.reverse();
                        for dir in dirs {
                            std::fs::create_dir(dir).at(dir)?;
                        }
                        crate::sys::fs::tag(&top).at(&top)
                    };
                    runtime.blocking(0, make).await?;
                }
                if !homes.is_empty() {
                    let make = move || homes.iter().try_for_each(super::home::Home::make);
                    runtime.blocking(0, make).await?;
                }
                if let Some(proof) = proof {
                    runtime
                        .blocking(0, move || std::fs::create_dir(&proof).at(&proof))
                        .await?;
                }
                if let Some(project) = project {
                    runtime
                        .blocking(project.1.len(), move || super::cases::create(&project))
                        .await?;
                }
                if let Some((policy, (unit, portable), store, dir)) = confinement
                    && let Some(result) = super::team::compile(
                        (runtime, &token, stop),
                        policy,
                        (&unit, &portable),
                        (&store, &dir),
                        (index, heard),
                    )
                    .await?
                {
                    return Ok(result);
                }
                #[cfg(target_os = "macos")]
                if let Some(path) = bundle_info.clone() {
                    runtime
                        .blocking(0, move || std::fs::write(path, super::link::BUNDLE_INFO))
                        .await?;
                }
                if let Some((path, text)) = file {
                    runtime.blocking(text.len(), move || std::fs::write(path, text)).await?;
                }
                // The standard error of a build script is not rustc, so it gives no message.
                #[cfg(windows)]
                let projection = match &draft {
                    Some(source) => source.prepare(runtime, stop.wait()).await,
                    None => None,
                };
                let process = process::run_holding_output(
                    runtime,
                    &spec,
                    &token,
                    stop.wait(),
                    move |line| {
                        if !run
                            && !(observe_loader && crate::format::trace::loader::diagnostic(line))
                            && let Some(message) = message(line)
                        {
                            if let Message::Artifact(path) = &message
                                && let Some((send, _)) = metadata.take_if(|(_, file)| path == file)
                            {
                                assert!(send.send(()));
                                return;
                            }
                            heard.borrow_mut().push((index, message));
                        }
                    },
                    output,
                    #[cfg(windows)]
                    projection,
                );
                let result = match ahead {
                    Some((mut receive, clang, notes)) => {
                        let read = async {
                            // An early error drops the only sender when the compiler ends.
                            if receive.next().await.is_some() {
                                super::link::read_ahead(runtime, clang, notes).await;
                            }
                        };
                        rt::both(process, read).await.0
                    }
                    None => process.await,
                };
                #[cfg(target_os = "macos")]
                if let Some(path) = bundle_info {
                    runtime
                        .blocking(0, move || std::fs::remove_file(&path).at(&path))
                        .await?;
                }
                #[cfg(windows)]
                if result.as_ref().is_ok_and(|result| result.cleaned)
                    && let Some(msvc) = msvc
                {
                    runtime.blocking(0, move || msvc.remove()).await?;
                }
                result
            }
            .await
            .map_err(|error| {
                let name = match run {
                    true => "the build script".to_owned(),
                    false => format!("`{}`", spec.program.display()),
                };
                Diagnostic::error("SR5004", format!("cannot start {name}: {error}"))
            });
            // A process that the scheduler stopped gives no result, and the scheduler starts it again. The stop ends
            // its trace early, so the trace shows no fault of the draft.
            let ended = match (ended, candidate) {
                (Ok(result), Some(((saved, prefix, tracer, root, (served, backend)), writes)))
                    if result.cleaned && result.status != process::Status::Cancelled =>
                {
                    let keeps = spec.keeps;
                    let refused = runtime
                        .read_trace(move || {
                            let mut refused = None;
                            let trace = trace::read(
                                &tracer,
                                &prefix,
                                (&root, None),
                                &[],
                                (source.as_deref(), skipped.as_deref(), served.as_deref()),
                                (
                                    started,
                                    trace::Scope::Candidate(
                                        &saved,
                                        (&writes, &keeps),
                                        &mut refused,
                                        (!run, backend.as_deref()),
                                        #[cfg(windows)]
                                        draft.as_deref(),
                                    ),
                                ),
                            );
                            refused.or_else(|| {
                                trace
                                    .paths
                                    .iter()
                                    .find_map(|(name, look)| saved.alias(&root, name, *look))
                            })
                        })
                        .await;
                    refused.map_or(Ok(result), Err)
                }
                (ended, _) => ended,
            };
            let ended = match (ended, archive) {
                (Ok(result), Some(archive))
                    if result.cleaned && matches!(result.status, process::Status::Exited(0)) =>
                {
                    runtime.blocking(usize::MAX, archive).await.map(|()| result)
                }
                (ended, _) => ended,
            };
            let (refused, missing) = Rule::denied(runtime, rule, &ended, spec.env).await;
            Ran {
                ended,
                token,
                refused,
                missing,
            }
        }
    }

    /// The rustdoc of step `index`, after the actions ([`Lowering::lower`]), in the output directory of `miss`, under
    /// the tracer. The trace of a local step also leaves out the doc directory, which it writes. The process stops once
    /// `stop` wakes it, and ends with the build, as for each action.
    pub(super) fn start_step<'r>(
        &self,
        (runtime, stop): (&'r rt::Context, &'r Stop),
        index: usize,
        (miss, token): (&mut Miss, Token),
    ) -> impl Future<Output = (Ran, Vec<Message>)> + use<'r> {
        let skip = self.skipped(index);
        let out = self.store.path(&miss.dir);
        let names = self.names.read();
        let unit = self.lowering.unit(index).0;
        let mut resolved = self.resolved((&names, unit), (&out, None), self.started(index));
        self.lowering.lower(self.units, &names, index, &mut resolved);
        super::doc::arguments(self.lowering, index, self.doc_parts, &mut resolved);
        let Resolved {
            program,
            dir,
            mut args,
            mut env,
            ..
        } = resolved;
        env.extend(miss.declared.iter().map(|(name, value)| (name.into(), value.clone())));
        self.loader(index, &mut env);
        let own = (self.own.contains(&index))
            .then(|| self.own_out_dir(&names, unit, &miss.operation.temporary().join(index.to_string())))
            .flatten();
        let writes = match self.others(index) {
            true => (self.writes(unit, miss).into_iter()).chain(skip.clone()).collect(),
            false => Vec::new(),
        };
        if !writes.is_empty() && !process::contains() {
            self.unruled.set(true);
        }
        miss.trace = None;
        let observer = if let trace::Tracing::Ready(Some(tracer)) = &self.tracer {
            let prefix = miss.operation.report("");
            env.retain(|(name, _)| name.to_str().is_none_or(|name| !trace::temporary(name)));
            env.extend(trace::temporaries(&miss.operation.temporary()));
            miss.trace = Some(prefix.clone());
            Some(tracer.observation(&prefix, (None, skip.as_deref(), None), None))
        } else {
            None
        };
        #[cfg(target_os = "macos")]
        let writes = Self::xcrun_cache(miss, writes, &mut env);
        // rustdoc takes its arguments from a file where a compile does ([`LINE`]).
        let file = argument_file(&miss.operation, &mut args);
        let rule = self.rule(index, miss, &writes, &[]).filter(|_| !writes.is_empty());
        let mut spec = ProcessSpec {
            stdout: false,
            writes,
            own,
            ..ProcessSpec::new(program, args, env, dir)
        };
        spec.observation = observer;
        async move {
            let mut messages = Vec::new();
            let ended = async {
                if let Some((path, text)) = file {
                    runtime.blocking(text.len(), move || std::fs::write(path, text)).await?;
                }
                // The write rule takes a directory that exists.
                if let Some(doc) = skip {
                    runtime
                        .blocking(0, move || std::fs::create_dir_all(&doc).at(&doc))
                        .await?;
                }
                process::run(runtime, &spec, &token, stop.wait(), |line| {
                    messages.extend(message(line))
                })
                .await
            }
            .await
            .map_err(|error| {
                Diagnostic::error("SR5004", format!("cannot start `{}`: {error}", spec.program.display()))
            });
            let (refused, missing) = Rule::denied(runtime, rule, &ended, spec.env).await;
            (
                Ran {
                    ended,
                    token,
                    refused,
                    missing,
                },
                messages,
            )
        }
    }

    /// Inputs observed by action `index` in `miss`, its purity, a path that changed while it ran, and what the open of
    /// each read gave of its file ([`trace::Opens`]), or `None` when it lacks a variable ([`Exec::variables`]). A traced
    /// run observed its trace, and each path of its dep-info `info` must be in it. Elsewhere it observed each path of
    /// `info`. Each variable of the dep-info counts, and each one that an error of `rendered` names. Each path has its
    /// digest now, once. Store and sysroot paths stay out, also by their real paths, because keys already hold them. A
    /// compile that `failed` keeps its result only with a complete trace: each process wrote its record, proc macros
    /// included, with no gap and no other effect. rustc writes no dep-info when it stops before the expansion of the crate
    /// ends, as at a parse error, so the trace of a failed compile holds each read. A step of a doc request writes no
    /// dep-info, so its trace alone gives what it observed.
    pub(super) async fn observe(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &mut Miss,
        (info, rendered, failed): (Option<Result<depinfo::DepInfo, Failed>>, &[Reported], bool),
        result: Option<&ProcessResult>,
    ) -> Result<Option<Seen>, Failure> {
        let mut info = match info {
            Some(info) => info?,
            None if failed || matches!(self.runs(index), Runs::Doc(_)) => depinfo::DepInfo::default(),
            None => return Err(unreadable(Path::new("dep-info"), &"rustc wrote none")),
        };
        // Expansion can fail before rustc writes dep-info. The invocation still declares its relative crate root.
        // Require the trace to confirm that read. Each other undeclared read still binds the result to its copy.
        if failed && info.paths.is_empty() && self.draft_compile(index) && self.bound(index) {
            let unit = &self.units.units[self.lowering.unit(index).0];
            let names = self.names.read();
            if crate::toolchain::lower::package_dir(&names, unit, None).0 == Symbol::Root {
                info.paths.push(crate::sys::fs::slashed(
                    &Path::new(names.text(unit.dir)).join(names.text(unit.path)),
                ));
            }
        }
        // An enforced compiler reads only its frozen package, keyed tools and declared libraries.
        // A local fallback still uses the trace of its ordinary invocation.
        let enforced = miss
            .team
            .as_ref()
            .is_some_and(|team| !team.traced && team.portable.load(std::sync::atomic::Ordering::Relaxed));
        // A tool can name a path of the store by its real path, as Clippy names its configuration.
        let store = self.store.path("");
        let real = (cx.runtime().real_path(store.clone()).await).unwrap_or_else(|_| store.clone());
        if let Some(team) = miss.team.as_ref().filter(|team| !team.traced) {
            // Lowering keys each literal script directive. A path or a value from the shell can identify the producer.
            let run = self.lowering.run_of[self.lowering.unit(index).0];
            let script = run.and_then(|run| self.found(run));
            let generated = run.and_then(|run| {
                let dir = real.join(self.dir(run as usize)?);
                Some(self.out_dir(&self.names.read(), run as usize, &dir))
            });
            let mut foreign = info.env.iter().any(|(name, value)| {
                // Lowering supplies and keys the package name and each part of its version.
                if matches!(
                    name.as_str(),
                    "CARGO_PKG_NAME"
                        | "CARGO_PKG_VERSION"
                        | "CARGO_PKG_VERSION_MAJOR"
                        | "CARGO_PKG_VERSION_MINOR"
                        | "CARGO_PKG_VERSION_PATCH"
                        | "CARGO_PKG_VERSION_PRE"
                ) {
                    return false;
                }
                if name == "OUT_DIR" {
                    return generated
                        .as_deref()
                        .is_none_or(|dir| value.as_deref().map(Path::new) != Some(dir));
                }
                !script
                    .iter()
                    .flat_map(|found| &found.env)
                    .any(|(key, part)| key == name && part.at.is_none() && value.as_ref() == Some(&part.text))
            });
            for path in &mut info.paths {
                let snapshot = (team.stored.as_ref())
                    .and_then(|(snapshot, package)| Some(package.join(Path::new(path).strip_prefix(snapshot).ok()?)));
                match snapshot {
                    Some(source) => {
                        *path = (source.into_os_string().into_string())
                            .map_err(|_| unreadable(Path::new("dep-info"), &"the package path is not UTF-8"))?;
                    }
                    None => {
                        foreign |= Path::new(path).is_absolute()
                            && !generated.as_ref().is_some_and(|dir| Path::new(path).starts_with(dir))
                    }
                }
            }
            if foreign {
                team.portable.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let compiler = self.compiler(self.lowering.unit(index).0);
        let runs: Vec<PathBuf> = [&store, &real]
            .into_iter()
            .flat_map(|dir| trace::RUNS.map(|run| dir.join(run)))
            .collect();
        let mut skipped = vec![store, real, compiler.sysroot.clone(), compiler.base.clone()];
        // The sources of a standard library are in their own sysroot. No key holds them, and a trace leaves them out.
        let inside = skipped.extract_if(.., |dir| self.root.starts_with(dir)).count() > 0;
        // A build script can make a link in its output directory. The file elsewhere that a path of dep-info leads to is the
        // input then, as in a trace.
        let below = |dirs: &[PathBuf], path: &Path| dirs.iter().any(|dir| path.starts_with(dir));
        let mut needed: Vec<PathBuf> = info.paths.into_iter().map(PathBuf::from).collect();
        if needed.iter().any(|path| below(&runs, path)) {
            let skipped = skipped.clone();
            let led = move |path: PathBuf| {
                let form = crate::sys::fs::led(&path, true, |path| below(&runs, path), |path| below(&skipped, path));
                form.unwrap_or(path)
            };
            needed = (cx.runtime())
                .blocking(0, move || needed.into_iter().map(led).collect())
                .await;
        }
        // The tracer of an outer run traces each compile. The inputs of the build stay those of a build with no outer run.
        let mut trace = match enforced {
            true => None,
            false => (self.trace(cx, index, miss, &needed).await?).filter(|_| self.needs_trace(index)),
        };
        let named: Vec<String> = (info.env.into_iter().map(|(name, _)| name))
            .chain(super::schedule::undefined(rendered).map(|(name, _)| name))
            .collect();
        let (mut read, taken) = (FastSet::default(), self.taken(index));
        if let Some(trace) = &trace {
            read = self.supplied(index, Some(&trace.variables));
        }
        // Only a complete trace proves that a compile left an artifact file alone: a linker or an assembler can read one
        // that dep-info does not name.
        let complete = (trace.as_ref()).is_some_and(|trace| trace.purity == Purity::Tracked);
        if !complete && let Some(team) = miss.team.as_ref().filter(|team| team.traced) {
            team.portable.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        if !complete && self.needs_trace(index) {
            read.extend(taken.iter().map(|(name, _)| name.clone()));
        }
        let Some(env) = (self.variables(cx, (index, miss), &named, trace.as_ref(), read)).await? else {
            return Ok(None);
        };
        let top = self.checkout(cx).await;
        // Each file of dep-info by its observed name, in the order of rustc: the root of the crate comes first. `rank`
        // gives the place of each name in that order.
        let mut files: Vec<OsString> = Vec::with_capacity(needed.len());
        let mut rank: FastMap<OsString, usize> = FastMap::default();
        // Each absolute dep-info name below the checkout, keyed by its trace name.
        let mut fixed: FastMap<OsString, OsString> = FastMap::default();
        for path in &needed {
            // A canonical path has the `\\?\` prefix on Windows.
            let absolute = crate::sys::fs::plain(self.root.join(path));
            if below(&skipped, &absolute) {
                continue;
            }
            let place = (self.root.as_path(), top.as_deref());
            let traced = trace::name(place, &absolute);
            // Clippy names its configuration by its real path. It finds the file from the worktree of the compile,
            // so the name follows the worktree, and another worktree checks its own file.
            let config = matches!(
                absolute.file_name().and_then(OsStr::to_str),
                Some("clippy.toml" | ".clippy.toml")
            );
            let name = match config && self.lowering.runs_clippy(self.lowering.unit(index).0) {
                true => traced.clone(),
                false => trace::dependency(place, &self.root, path),
            };
            if traced != name {
                fixed.insert(traced, name.clone());
            }
            if let Entry::Vacant(entry) = rank.entry(name) {
                files.push(entry.key().clone());
                entry.insert(files.len() - 1);
            }
        }
        // Whether a process read a file below the root that nothing names ([`Exec::binds`]).
        let mut undeclared = false;
        let (mut names, purity) = match &mut trace {
            Some(trace) => {
                let mut names = std::mem::take(&mut trace.paths);
                if inside {
                    names.extend(files.into_iter().map(|name| (name, Look::Content)));
                }
                // A traced compile keeps the order of its dep-info, as a compile with no trace does. Each other path
                // follows in name order. So a trace changes no reason that the order gives, such as the change that
                // `--since` names.
                let order = |name: &OsString| rank.get(fixed.get(name).unwrap_or(name)).copied();
                // The invocation holds the root of a linker argument as a symbol, so each worktree names its own file.
                let links = LazyCell::new(|| {
                    miss.lines
                        .iter()
                        .filter_map(|line| line.strip_prefix("-C link-arg="))
                        .map(|arg| arg.replace('\\', "/"))
                        .collect::<Vec<_>>()
                });
                let linked = |name: &OsString| {
                    if links.is_empty() {
                        return false;
                    }
                    let file = format!("{{root}}/{}", name.display());
                    links.iter().any(|arg| arg.ends_with(&file))
                };
                // rustc reads the source of a library again to find a format string or an unused `mut` of its macro. Only
                // the dep-info of the library names that source.
                let libraries = LazyCell::new(|| self.units.libraries(self.lowering.unit(index).0));
                let defines = |name: &OsString| {
                    let path = self.root.join(name);
                    let below = |library: Id<Unit>| {
                        let source = self.source(library.index());
                        source.parent().is_some_and(|dir| path.starts_with(dir))
                    };
                    path.extension() == Some(OsStr::new("rs")) && libraries.iter().any(below)
                };
                // A search names a program, and no file.
                undeclared = (names.iter()).any(|(name, look)| {
                    matches!(look, Look::Content | Look::Entries)
                        && !Path::new(name).is_absolute()
                        && order(name).is_none()
                        && !linked(name)
                        && !defines(name)
                });
                names.sort_by_cached_key(|(name, _)| order(name).unwrap_or(usize::MAX));
                (names, trace.purity.clone())
            }
            None => (
                files.into_iter().map(|name| (name, Look::Content)).collect(),
                Purity::Tracked,
            ),
        };
        // rustc looked for the other file of each module that it found: `a/m/mod.rs` beside `a/m.rs`, and the reverse.
        // Both make an error, so an untraced compile keys the kind of the other. The first file of dep-info is the root
        // of the crate, which has no other file.
        if trace.is_none() {
            let twins: Vec<OsString> = (names.iter().skip(1))
                .filter_map(|(name, _)| Some(twin(name.to_str()?)?.into()))
                .collect();
            for twin in twins {
                if let Entry::Vacant(entry) = rank.entry(twin) {
                    names.push((entry.key().clone(), Look::Kind));
                    entry.insert(names.len() - 1);
                }
            }
        }
        if !complete {
            for name in self.artifact_names(index, top.as_deref()) {
                let input = (name, Look::Content);
                if !names.contains(&input) {
                    names.push(input);
                }
            }
        }
        // The output can hold the path of a file that its compile read, so the record names the directory of the file.
        let read = |name: &str| (env.iter()).any(|(known, _)| process::same_variable(super::shell::name(known), name));
        let dirs = (taken.iter().filter(|(name, _)| read(name))).filter_map(|&(_, producer)| self.dir(producer));
        miss.runs.extend(dirs.map(str::to_owned));
        miss.runs.sort_unstable();
        miss.runs.dedup();
        let mut paths = Vec::with_capacity(names.len());
        for (name, look) in names {
            let digest = observed_digest(cx, (&self.root, &self.project), &name, look, trace.as_ref()).await?;
            paths.push((name, look, digest));
        }
        let drifted = (trace.as_ref())
            .and_then(|trace| trace.drifted(&paths))
            .map(|name| trace::path(&self.root, name));
        let opens = trace
            .as_mut()
            .map(|trace| std::mem::take(&mut trace.opens))
            .unwrap_or_default();
        // Validate each reply under its trace name. Then save the absolute path that rustc used for the file.
        if trace.is_some() && !fixed.is_empty() {
            for (name, look, _) in &mut paths {
                if *look != Look::Served
                    && let Some(absolute) = fixed.get(name)
                {
                    name.clone_from(absolute);
                }
            }
        }
        let (answers, placed) = self.answers(cx, index, miss).await?;
        paths.extend(answers);
        if let Some(team) = miss.team.as_ref().filter(|team| !team.traced) {
            paths.extend(team.observed.paths.iter().cloned());
        }
        let quoted = self.quoted(cx, index, rendered, &mut paths).await?;
        let mut verified = !self.opaque_backend(index);
        let backend = self.observed_backend(&self.names.read(), index);
        if let Some(backend) = backend {
            let inputs = result
                .filter(|result| result.stderr.complete() && !failed && trace.is_some())
                .and_then(|result| {
                    crate::format::trace::loader::paths(
                        result.stderr.reader().ok()?,
                        &backend.library,
                        trace.as_ref()?.process?,
                    )
                });
            verified = inputs.is_some();
            if let Some(inputs) = inputs {
                let known: FastMap<_, _> = paths
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, how, _))| *how == Look::Content)
                    .map(|(index, (name, _, _))| (name.clone(), index))
                    .collect();
                // The loader also names the link of the tracer, in the private directory of this run.
                for input in (inputs.into_iter()).filter(|input| !input.starts_with(miss.operation.dir())) {
                    let name = input.into_os_string();
                    let digest = if let Some(&at) = known.get(&name) {
                        paths[at].1 = Look::Loader;
                        paths[at].2
                    } else {
                        let value = self.digest(cx, &name, Look::Loader).await?;
                        paths.push((name.clone(), Look::Loader, value));
                        value
                    };
                    if name == backend.library && digest != Some(backend.file) {
                        verified = false;
                    }
                }
            }
        }
        let purity = if !quoted {
            Purity::Impure("a compiler diagnostic names an unverified source".to_owned())
        } else if !verified {
            Purity::Impure("the selected backend has unverified loader inputs".to_owned())
        } else {
            purity
        };
        let purity = match (purity, failed, trace.is_some()) {
            // Its dep-info proves the reads of a failed check that keeps facts, as for a check that passes. No build
            // replays its diagnostics, and its record needs dep-info that names each error ([`Exec::record_errors`]).
            (Purity::Tracked, true, false) if self.keeps_facts(index) => Purity::Tracked,
            (Purity::Tracked, true, false) => Purity::Impure("it failed with no trace".to_owned()),
            (Purity::ToolBound, true, _) => Purity::Impure("it failed, and a process of it wrote no record".to_owned()),
            (Purity::Local(reason), true, _) => Purity::Impure(reason),
            (purity, ..) => purity,
        };
        // No key holds the path of a worktree or of the private copy of a draft, so a compile that can hold that path
        // serves this workspace alone: one whose proc macro learned where it runs or read a file ([`Exec::binds`]), one
        // that got the path from `$CARGO`, and one that read a file of the worktree by an absolute path. No record shows
        // whether the compile of another worktree reads the same file or its own.
        // Clippy itself asks for the lints of `clippy::cargo`, whose messages hold no path of the answer. The trace marks a
        // proc macro that asks.
        let placed = placed
            && !(self.lowering.runs_clippy(self.lowering.unit(index).0)
                && (trace.as_ref()).is_some_and(|trace| !(trace.asked.loaded || trace.asked.named)));
        let purity = match placed || !fixed.is_empty() || self.binds(index, trace.as_ref(), undeclared) {
            true => purity.in_workspace(),
            false => purity,
        };
        self.trial_files(&mut paths);
        Ok(Some((Observed { paths, env }, purity, (drifted, opens))))
    }

    /// The prefix of the standard library in source locations, including inlined functions of another crate.
    fn library_prefix<'n>(&self, index: usize, names: &'n Interner) -> Option<&'n str> {
        crate::toolchain::sysroot_of(&self.root)?;
        let unit = &self.units.units[self.lowering.unit(index).0];
        self.units.codegen[unit.codegen.index()]
            .rustflags
            .iter()
            .rev()
            .find_map(|&flag| names.text(flag).strip_prefix(super::library::REMAP))
    }

    /// Files whose text a message can show without a corresponding input in the record.
    /// Use the same location as the report for a workspace lint at line zero of the private configuration.
    async fn missing_sources(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        diagnostics: &[Reported],
        paths: &[(OsString, Look, Option<B3>)],
    ) -> BTreeSet<PathBuf> {
        let mut missing = BTreeSet::new();
        if diagnostics.is_empty() {
            return missing;
        }
        let library = self.library_prefix(index, &self.names.read()).map(PathBuf::from);
        for diagnostic in diagnostics.iter().filter(|d| d.renders()) {
            let config = if super::private_config(diagnostic) {
                super::clippy_root(diagnostic, &self.named(index), &self.root, &self.store)
                    .and_then(|(_, root)| Some((diagnostic.primary()?.file, root)))
            } else {
                None
            }
            .or_else(|| clippy_config(diagnostic, &self.root));
            for name in diagnostic.files() {
                let file = match &config {
                    Some((from, root)) if name == *from => root.as_path(),
                    _ => Path::new(name.as_ref()),
                };
                // A UI case compiles an absolute name. The standard library compiles relative names.
                let resolved;
                let file = if self.ui(index)
                    && let Ok(relative) = file.strip_prefix(super::CASE_ROOT)
                {
                    resolved = self.root.join(relative);
                    &resolved
                } else if let Some(relative) = library.as_ref().and_then(|root| file.strip_prefix(root).ok()) {
                    relative
                } else if cfg!(windows) && file.components().any(|part| part == std::path::Component::ParentDir) {
                    // A span keeps the parent steps that Windows removed from the recorded dependency.
                    let top = self.checkout(cx).await;
                    resolved = trace::dependency((&self.root, top.as_deref()), &self.root, file).into();
                    &resolved
                } else {
                    file.strip_prefix(".").unwrap_or(file)
                };
                if !paths
                    .iter()
                    .any(|(path, look, digest)| *look == Look::Content && digest.is_some() && Path::new(path) == file)
                {
                    missing.insert(file.to_owned());
                }
            }
        }
        missing
    }

    /// A diagnostic can quote a library file absent from the caller's dep-info.
    /// Take only names that the compiler of a dependency read. Never open an arbitrary diagnostic path.
    async fn quoted(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        diagnostics: &[Reported],
        paths: &mut Vec<(OsString, Look, Option<B3>)>,
    ) -> Result<bool, Failure> {
        let mut missing = self.missing_sources(cx, index, diagnostics, paths).await;
        if missing.is_empty() {
            return Ok(true);
        }
        let libraries = self.units.libraries(self.lowering.unit(index).0);
        let inputs: Vec<_> = libraries
            .iter()
            .filter_map(|id| {
                let done = self.done[id.index()].as_ref()?;
                done.impure.is_none().then_some((done.invocation, done.observed))
            })
            .collect();
        let (store, workspace) = (self.store.clone(), self.workspace.clone());
        let found = cx
            .runtime()
            .blocking(0, move || {
                let mut found = Vec::new();
                for input in inputs {
                    let Some(record) = super::recorded(&store, input, &workspace) else {
                        continue;
                    };
                    for (name, look, digest) in record.observed.paths {
                        if look == Look::Content && digest.is_some() && missing.remove(Path::new(&name)) {
                            found.push((name, look, digest));
                        }
                    }
                    if missing.is_empty() {
                        return Some(found);
                    }
                }
                None
            })
            .await;
        let Some(found) = found else { return Ok(false) };
        for (name, look, digest) in found {
            if self.digest(cx, &name, look).await? != digest {
                return Ok(false);
            }
            paths.push((name, look, digest));
        }
        Ok(true)
    }

    /// Queries that subrosa answers as `$CARGO` during action `index` in `miss`. Each answer has its current
    /// digest. A read of `RUST_BUILD_FACTS` needs no key: the key holds each fact of the file. The digest holds no path of
    /// this checkout, so the result says also whether an answer gave one to the process.
    pub(super) async fn answers(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &Miss,
    ) -> Result<(Vec<(OsString, Look, Option<B3>)>, bool), Failure> {
        if !self.asks(index) {
            return Ok((Vec::new(), false));
        }
        let queries = run::reported(miss, index, '+');
        let placed = queries
            .iter()
            .any(|query| crate::view::cargo::Ask::names_checkout(query));
        let mut answers = Vec::with_capacity(queries.len());
        for query in queries {
            let query = OsString::from(query);
            let digest = self.digest(cx, &query, Look::Answer).await?;
            answers.push((query, Look::Answer, digest));
        }
        Ok((answers, placed))
    }

    /// The trace of the run of action `index` in `miss`, when it ran under the tracer. Each path of
    /// `needed`, relative to the root or absolute, must be in it. Each path that the run wrote is a write of this build,
    /// and the engine takes each input that it linked as linked.
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit a written or a linked path.
    pub(super) async fn trace(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &mut Miss,
        needed: &[PathBuf],
    ) -> Result<Option<trace::Trace>, Failure> {
        let (unit, run) = self.lowering.unit(index);
        let (Some(prefix), trace::Tracing::Ready(Some(tracer))) = (miss.trace.take(), &self.tracer) else {
            // With no trace, the script can have written each source.
            miss.left.hidden = run && !self.others(index);
            if run {
                cx.compare_written(&miss.left, &[]).await?;
            }
            return Ok(None);
        };
        let needed: Vec<PathBuf> = needed.iter().map(|path| self.root.join(path)).collect();
        let top = self.checkout(cx).await;
        let (tracer, root) = (Arc::clone(tracer), self.root.clone());
        #[cfg(windows)]
        let draft = miss.draft.take();
        let served = self.served(miss).cloned();
        let source = miss.copy.map(|_| self.copy(index, &self.store.path(&miss.dir)).2);
        let skip = self
            .skipped(index)
            .or_else(|| miss.relative_out.as_ref().map(|path| self.root.join(path)));
        let clippy = (!run && self.lowering.runs_clippy(unit)).then(|| {
            let member = self.root.join(self.names.read().text(self.units.units[unit].dir));
            (member, self.project.trial.is_some())
        });
        let component = self.known_backend(&self.names.read(), index);
        let requests = self.requests(index);
        let scripts: Vec<PathBuf> = (self.scripts.borrow().iter())
            .filter(|other| run && **other != prefix)
            .cloned()
            .collect();
        let package = self.package_dir(unit, &self.names.read());
        let home = (cx.runtime().real_path(package.clone()).await).unwrap_or_else(|_| package.clone());
        let (real, started) = (home.clone(), miss.started.time);
        let products = self.units.generator(index).map(|_| self.project.out_of(&root));
        let trace = (cx.runtime())
            .read_trace(move || {
                let place = (root.as_path(), top.as_deref());
                let scope = match run {
                    true => trace::Scope::Action((&scripts, &real, products.as_deref())),
                    false => trace::Scope::Compile {
                        backend: component.as_deref(),
                        requests,
                        clippy: clippy.as_ref().map(|(member, trial)| (member.as_path(), *trial)),
                        #[cfg(windows)]
                        draft: draft.as_deref(),
                    },
                };
                trace::read(
                    &tracer,
                    &prefix,
                    place,
                    &needed,
                    (source.as_deref(), skip.as_deref(), served.as_deref()),
                    (started, scope),
                )
            })
            .await;
        // A write earlier in the build cannot reconcile two different replies to this action.
        if let Some(path) = trace.conflicting().map(|name| trace::path(&self.root, name))
            && cx.sourced(&path)
        {
            super::report(cx, |report| {
                report.changed.get_or_insert(path);
            });
        }
        // The write rule keeps the code of others out of the sources.
        miss.left.hidden = run && trace.hidden && !self.others(index);
        // A tree that the run declares must hold the same before and after it.
        let declared: Vec<PathBuf> = (miss.sets.iter().flat_map(|set| &set.paths))
            .filter(|(_, look)| *look == Look::Tree)
            .map(|(name, _)| trace::path(&self.root, name))
            .collect();
        // The real root names observed paths, and the root of the request names those of the plan. A process names a
        // path from its working directory, and on Unix `..` after a link names the parent of the target of the link.
        // So the real path of the entry, or of its directory when the entry is gone, names the file that it wrote.
        // The plan names a file of a linked member through the link.
        let mut paths = trace
            .written
            .iter()
            .map(|name| trace::path(&self.root, name))
            .enumerate();
        while paths.len() != 0 {
            let batch = cx
                .runtime()
                .start_batch("written paths", rt::BATCH, &mut paths, move |(at, path)| {
                    let real = fs::real_name(&path).unwrap_or_else(|| path.clone());
                    // An entry without a stat has no identity that can vouch for a later read.
                    let stat = if run { fs::metadata(&real).ok() } else { None };
                    (at, path, real, stat)
                })
                .await;
            for (at, path, real, stat) in batch.finish().await {
                let member = real
                    .strip_prefix(&home)
                    .map_or_else(|_| path.clone(), |rest| package.join(rest));
                let request = self.project.dir.join(&trace.written[at]);
                cx.wrote(&real)?;
                if member != real {
                    cx.wrote(&member)?;
                }
                if request != real && request != member {
                    cx.wrote(&request)?;
                }
                if let Some(stat) = stat {
                    miss.left.insert([path, real, member], &stat);
                }
            }
        }
        // An input that a process linked, at the path that the check of its run takes.
        for name in &trace.linked {
            cx.linked(&trace::path(&self.root, name))?;
        }
        // Keying read an input before the run left it, so the key of the run and each later reader take it again.
        if miss.left.hidden || run && !trace.written.is_empty() {
            cx.compare_written(&miss.left, &declared).await?;
        }
        Ok(Some(trace))
    }

    /// The top of the checkout of the root ([`crate::sys::fs::checkout`]), which the name of a path of an observed
    /// set needs. The first run of the build that names a path finds it. So a build that runs
    /// nothing looks for no checkout. The copy of an edit set is below the saved workspace, so its top is that of the
    /// workspace. The copy then names each file around it from its own root, and the workspace checks its own file.
    pub(super) async fn checkout(&self, cx: &mut Cx<'_>) -> Option<PathBuf> {
        if let Some(top) = self.checkout.get() {
            return top.clone();
        }
        let saved = self.candidate.as_ref().map(|view| view.saved.clone());
        let root = saved.clone().unwrap_or_else(|| self.root.clone());
        let find = move || crate::sys::fs::checkout(&root).map(Path::to_path_buf).or(saved);
        let top = cx.runtime().blocking(0, find).await;
        self.checkout.get_or_init(|| top).clone()
    }

    /// The first input of `observed` that changed while the run of `miss` ran, or that cannot show that it did not,
    /// and whether it moved ([`Cx::changed`]). A path of `opens` must show no change since the run opened it. An input
    /// that moved comes first.
    pub(super) async fn drifted(
        &self,
        cx: &mut Cx<'_>,
        miss: &Miss,
        observed: &Observed,
        opens: &trace::Opens,
    ) -> Result<Option<(PathBuf, bool)>, Failure> {
        let (mut files, mut dirs, mut listed, mut kinds, mut rights) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (name, look, _) in &observed.paths {
            let path = trace::path(&self.root, name);
            let opened = opens.get(&path).copied();
            match look {
                Look::Content | Look::Loader => files.push((path, opened)),
                Look::Tree => dirs.push((path, true)),
                Look::Entries => listed.push((path, opened)),
                Look::Kind => kinds.push(path),
                Look::Rights => rights.push(path),
                // The trace checked the native result after execution. The engine checks its value again at publication.
                Look::Metadata(_) => {}
                // `PATH` is a variable of the host, which a run reads at its start. An answer and a served file come
                // from the facts of the build. An SDK comes from the developer directory, which an install changes.
                Look::Search | Look::Answer | Look::Served | Look::Sdk => {}
            }
        }
        let run = (miss.started, &miss.left);
        let found = [
            cx.changed::<Digest>(files.iter().map(|(path, held)| (path, *held)), run)
                .await?,
            cx.changed::<DirEntries>(listed.iter().map(|(path, held)| (path, *held)), run)
                .await?,
            cx.changed::<PathKind>(kinds.iter().map(|path| (path, None)), run)
                .await?,
            cx.changed::<Rights>(rights.iter().map(|path| (path, None)), run)
                .await?,
            cx.changed::<Tree>(dirs.iter().map(|key| (key, None)), run).await?,
        ];
        Ok(found.into_iter().flatten().min_by_key(|(_, moved)| !moved))
    }

    /// SR5012: the input `path` of action `index` changed while the action ran. A path below a
    /// spelling of the root (`sys::fs::below`) is relative to it.
    pub(super) fn drift(&self, index: usize, path: &Path) -> Diagnostic {
        let (unit, run) = self.lowering.unit(index);
        let (unit, names) = (&self.units.units[unit], self.names.read());
        let action = match (run, matches!(self.runs(index), Runs::Doc(_))) {
            (true, _) => format!("the build script of `{}`", names.text(unit.package)),
            (false, true) => format!("rustdoc of `{}`", names.text(unit.krate)),
            (false, false) => format!("the compile of `{}`", names.text(unit.krate)),
        };
        let path = crate::sys::fs::below(&self.project.dir, &self.root, path)
            .map_or_else(|| path.display().to_string(), slashed);
        let path = if path.is_empty() { "." } else { &path };
        Diagnostic::warning("SR5012", format!("`{path}` changed while {action} ran"))
            .note("subrosa keeps no result of that run, so the next build runs it again")
    }

    /// Takes `publication` on: it seals the output directory, unless it is sealed, and creates the records when
    /// `record` gives the directories of the build. A run whose producer has not published stops at its seal. `token`,
    /// while the action holds it, returns at the end.
    ///
    /// The job ends also after an interrupt drops the build, and its record then names the directory. So the directory
    /// leaves `record` before the job starts. A job that fails leaves its directory for store GC.
    pub(super) fn publish<'r>(
        &self,
        runtime: &'r rt::Context,
        mut publication: Box<Publication>,
        token: Option<Token>,
        record: Option<&mut Unpublished>,
    ) -> impl Future<Output = std::io::Result<Stage>> + use<'r> {
        for diagnostic in &mut publication.diagnostics {
            if let Some((from, name)) = clippy_config(diagnostic, &self.root) {
                diagnostic.rename(&from, &crate::sys::fs::slashed(&name));
            }
        }
        let (store, tokens, budget) = (self.store.clone(), runtime.tokens().clone(), runtime.buffers().clone());
        let records = record
            .map(|unpublished| unpublished.keep(&publication.miss.dir))
            .is_some();
        async move {
            let _token = token;
            let job = move || {
                let sealed = match publication.sealed.take() {
                    Some(sealed) => sealed,
                    None => publication.seal(&store, (&tokens, &budget))?,
                };
                if records {
                    publication.record(&store, sealed)
                } else {
                    if let Some(claim) = &mut publication.miss.claim {
                        claim.park();
                    }
                    publication.sealed = Some(sealed);
                    Ok(Stage::Sealed(publication))
                }
            };
            // The seal reads each output, which can be large, so it never runs on the root.
            runtime.blocking(usize::MAX, job).await
        }
    }

    /// The file of each artifact of each library in the input closure of `unit` that its link reads, for the slot of its
    /// compile, or none while a library has no result.
    fn library_files(&self, unit: usize) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let names = self.names.read();
        let test = self.test_library(unit);
        for library in &self.units.libraries(unit) {
            let at = library.index();
            let Some(dir) = self.dir(at) else {
                return Vec::new();
            };
            let dir = self.store.path(dir);
            self.lowering.file(self.units, &names, at, test == Some(at), |parts| {
                files.push(dir.join(parts[1..].concat()));
            });
        }
        files
    }

    /// The scratch directory of the tests and benches of the request, which `CARGO_TARGET_TMPDIR` names.
    pub(super) fn scratch(&self) -> PathBuf {
        super::materialize::scratch(&self.target)
    }

    /// The path of `symbol` for the action of the unit `unit` whose output directory is `out`, with its incremental slot
    /// `slot`. A compile that reads its libraries in its slot reads each library that it links there.
    fn path(
        &self,
        (names, unit): (&Interner, usize),
        symbol: Symbol,
        (store, out): (&Store, &Path),
        slot: Option<&Slot>,
        after: &str,
    ) -> OsString {
        let libraries = slot.and_then(|slot| slot.libraries.as_deref());
        let after = native(after);
        let mut value = match symbol {
            Symbol::Root => self.root.clone().into_os_string(),
            Symbol::ExternalRoot => {
                // Lowering supplies one separator before the declared package path, which can have its own root.
                let package = after.strip_prefix(std::path::MAIN_SEPARATOR).unwrap_or(&after);
                return crate::sys::fs::normal(&self.root.join(package)).into_os_string();
            }
            Symbol::Store => store.root().as_os_str().to_owned(),
            Symbol::Out => out.as_os_str().to_owned(),
            Symbol::Proof => out.join(PROOF).into_os_string(),
            Symbol::SlotLinker => slot
                .map(|slot| slot.dir.with_extension("link").into_os_string())
                .unwrap_or_default(),
            Symbol::Incremental => slot.map(|slot| slot.state.as_os_str().to_owned()).unwrap_or_default(),
            // With no directory of its unit, each name stays in the output directory of the run.
            Symbol::Split => {
                let mut remap = out.as_os_str().to_owned();
                remap.push("=");
                remap.push(slot.and_then(|slot| slot.split.as_deref()).unwrap_or(out));
                remap
            }
            Symbol::Link(_) if let Some(libraries) = libraries => libraries.as_os_str().to_owned(),
            Symbol::Output(action) | Symbol::Link(action) | Symbol::Taken(action) => (self.dir(action as usize))
                .map(|dir| store.path(dir).into_os_string())
                .unwrap_or_default(),
            // `Resolved::arg` gives each directory of the closure its own argument.
            Symbol::Closure(_) => OsString::new(),
            Symbol::Exe(unit) => self.exe(names, unit).into_os_string(),
            Symbol::File(unit) => self.private(unit).into_os_string(),
            Symbol::Scratch => self.scratch().into_os_string(),
            Symbol::Doc => self.doc_dir().into_os_string(),
            Symbol::Jobs => OsString::from(self.jobs.to_string()),
            Symbol::Cargo => crate::view::cargo::name(&self.sr).into_os_string(),
            Symbol::ToolchainCargo => self.compiler(unit).tool("cargo").into_os_string(),
            Symbol::Rustc => self.compiler(unit).rustc.clone().into_os_string(),
            Symbol::Rustdoc => self.compiler(unit).tool("rustdoc").into_os_string(),
            Symbol::Rustfmt => self.compiler(unit).tool("rustfmt").into_os_string(),
            Symbol::Clippy => self.compiler(unit).tool("clippy-driver").into_os_string(),
            Symbol::Collector => (self.compiler(unit).collector.clone().unwrap_or_default()).into_os_string(),
            Symbol::Sysroot => self.compiler(unit).sysroot.clone().into_os_string(),
        };
        value.push(&*after);
        value
    }

    /// The Rust dynamic libraries that an executable or procedural macro can load.
    pub(super) fn dynamic(&self, inputs: &[Input]) -> Vec<Id<Unit>> {
        if self.dylibs.is_empty() {
            return Vec::new();
        }
        let closure = self.units.closure(inputs);
        self.dylibs.iter().copied().filter(|id| closure.contains(*id)).collect()
    }

    /// A build script loads its linked libraries. A compiler loads those of its procedural macros.
    fn loaded(&self, index: usize) -> Vec<Id<Unit>> {
        let (unit, run) = self.lowering.unit(index);
        self.host_libraries(&self.units.units[unit].inputs, run)
    }

    /// The host libraries loaded by a build script or by procedural macros in a compiler or rustdoc process.
    fn host_libraries(&self, inputs: &[Input], build_script: bool) -> Vec<Id<Unit>> {
        if self
            .dylibs
            .iter()
            .all(|id| self.units.units[id.index()].role != crate::plan::Role::Host)
        {
            return Vec::new();
        }
        if build_script {
            return self.dynamic(inputs);
        }
        let mut libraries = Vec::new();
        for id in &self.units.closure(inputs) {
            let library = &self.units.units[id.index()];
            if library.kind == CrateKind::ProcMacro {
                libraries.extend(self.dynamic(&library.inputs));
            }
        }
        libraries.sort_unstable_by_key(|id| self.units.units[id.index()].id);
        libraries.dedup();
        libraries
    }

    /// Adds the search paths for code of action `index` that runs on the compiler host.
    fn loader(&self, index: usize, env: &mut Vec<(OsString, OsString)>) {
        let libraries = self.loaded(index);
        if libraries.is_empty() {
            return;
        }
        let dirs = libraries
            .into_iter()
            .filter_map(|id| Some(self.store.path(self.dir(id.index())?)));
        let compiler = self.compiler(self.lowering.unit(index).0);
        let sysroot = compiler.libraries(&compiler.host);
        let (name, dirs) = super::materialize::libraries(dirs.chain([sysroot]).collect(), |name| {
            env.iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        });
        if let Ok(paths) = std::env::join_paths(dirs) {
            env.push((name.into(), paths));
        }
    }

    /// The environment and library directories for a binary or the doctests of `unit`.
    /// A doctest links its test dependencies and can expand procedural macros on the host.
    pub(super) fn program(&self, unit: usize, doctest: Option<&[Input]>) -> (Vec<(OsString, OsString)>, Vec<PathBuf>) {
        let names = self.names.read();
        let mut resolved = self.resolved((&names, unit), (Path::new(""), None), self.entries.clone());
        let u = &self.units.units[unit];
        let triple = names.text(u.triple);
        let inputs = doctest.unwrap_or(&u.inputs);
        self.lowering.program(self.units, &names, (unit, inputs), &mut resolved);
        let macros = doctest.map_or_else(Vec::new, |inputs| self.host_libraries(inputs, false));
        let compiler = self.compiler(unit);
        let host = (!macros.is_empty() && triple != compiler.host).then(|| compiler.libraries(&compiler.host));
        let dynamic = self
            .dynamic(inputs)
            .into_iter()
            .chain(macros)
            .filter_map(|id| Some(self.store.path(self.dir(id.index())?)));
        let libraries = (resolved.args.into_iter().map(PathBuf::from))
            .chain(dynamic)
            .chain([self.target.clone(), compiler.libraries(triple)])
            .chain(host)
            .collect();
        (resolved.env, libraries)
    }

    /// What the compile of `unit` gets: each `--cfg` value in order, each variable, and its working
    /// directory. A variable that names the output of an action with no result is left out.
    pub(super) fn compile(&self, names: &Interner, unit: usize) -> Compiled {
        let mut compiled = Compiling {
            resolved: self.resolved((names, unit), (Path::new(""), None), Vec::new()),
            cfg: Vec::new(),
            after: false,
        };
        self.lowering.lower(self.units, names, unit, &mut compiled);
        Compiled {
            cfg: compiled.cfg,
            env: compiled.resolved.env,
            dir: compiled.resolved.dir,
        }
    }

    /// The `rustdoc --test` of the doctests at `at` of `Units::doctests`: its program, directory, arguments,
    /// and variables. It reads its standard output. A default Mac link takes the `clang` of Xcode and its SDK, as the
    /// compile of the library does ([`Exec::linker`]). Else rustc runs `/usr/bin/cc` and `/usr/bin/xcrun`, SIP programs
    /// that write no record, so no run of the doctests is reused.
    pub(super) fn doctest(&self, at: usize) -> ProcessSpec {
        let names = self.names.read();
        let (lib, inputs) = &self.units.doctests[at];
        // Use the physical checkout prefix in rustdoc arguments even when the store has an alias.
        let store = Store::new(resolved(self.store.root()));
        let mut resolved = self.resolved((&names, lib.index()), (Path::new(""), None), Vec::new());
        resolved.argument_store = &store;
        self.lowering
            .doctest(self.units, &names, (lib.index(), inputs), &mut resolved);
        let u = &self.units.units[lib.index()];
        #[cfg(target_os = "macos")]
        if self.lowering.macos(u) {
            super::link::debug_tool_path(self.xcode.as_ref(), &mut resolved.env);
        }
        if let Some(xcode) = &self.xcode
            && self.lowering.macos(u)
            && self.units.codegen[u.codegen.index()].linker.is_none()
        {
            let mut option = OsString::from("linker=");
            option.push(&xcode.clang);
            resolved.args.splice(0..0, ["-C".into(), option]);
            resolved
                .env
                .push(("SDKROOT".into(), xcode.sdk.clone().into_os_string()));
        }
        // rustdoc expands the library again, so a proc macro that wrote into `OUT_DIR` in its compile writes there again.
        let owned = (self.dir(lib.index())).is_some_and(|dir| owns(&self.store, dir));
        let place =
            (self.operation.as_ref().filter(|_| owned)).map(|operation| operation.temporary().join(at.to_string()));
        ProcessSpec {
            own: place.and_then(|place| self.own_out_dir(&names, lib.index(), &place)),
            ..ProcessSpec::new(resolved.program, resolved.args, resolved.env, resolved.dir)
        }
    }

    /// The path that the binary of `unit` takes among the final artifacts.
    pub(super) fn exe(&self, names: &Interner, unit: Id<Unit>) -> PathBuf {
        self.target.join(self.lowering.exe(self.units, names, unit.index()))
    }

    /// The directory in `target/` where a test finds the file of `unit`, by the unit ID. An edit of the source changes
    /// the file and keeps the path, so only a compile or a test that reads the file runs again. An ordinary binary of a
    /// package can have the same name.
    pub(super) fn private(&self, unit: Id<Unit>) -> PathBuf {
        let id = self.units.units[unit.index()].id.hex();
        self.target.join("deps").join(id.digits(16))
    }
}

/// The variables of an invocation, and the values that its key does not hold, as they are now.
#[derive(Default)]
pub(super) struct UnkeyedEnv {
    /// The name of each variable that the invocation sets.
    pub(super) set: Vec<String>,
    /// Each that names a path of the worktree: its root, its `target/tmp`, or a binary in its `target/`. A read that
    /// dep-info shows keys its value. A read that only a trace shows keys none: a tool of the toolchain reads such a
    /// variable to find a file, whose name follows the worktree. Code of the project that gets one serves its
    /// workspace alone ([`Exec::names_worktree`]).
    pub(super) paths: Vec<(String, Value)>,
    /// Each that the invocation does not key at all, with its value for the request, also unset. Each read keys its
    /// value.
    pub(super) selected: Vec<(String, Value)>,
}

/// A sink of the variables of an invocation whose values its key does not hold.
struct Unkeyed<'e> {
    resolved: Resolved<'e>,
    env: UnkeyedEnv,
}

impl Sink for Unkeyed<'_> {
    fn program(&mut self, _: Arg<'_>) {}

    fn dir(&mut self, _: Arg<'_>) {}

    fn arg(&mut self, _: Arg<'_>) {}

    fn var(&mut self, name: &str, value: Arg<'_>) {
        self.env.set.push(name.to_owned());
        match value {
            Arg::At {
                at: Symbol::Root | Symbol::Scratch | Symbol::Exe(_) | Symbol::File(_),
                ..
            } => (self.env.paths).push((name.to_owned(), Some(self.resolved.text(value)))),
            // The plan names the job limit symbolically. A script can list its value without asking by name.
            Arg::At { at: Symbol::Jobs, .. } => {
                (self.env.selected).push((name.to_owned(), Some(self.resolved.text(value))));
            }
            // No key holds a path of the store. The bytes of the file decide.
            Arg::At {
                at: Symbol::Taken(action),
                ..
            } => {
                let done = self.resolved.exec.done[action as usize].as_ref();
                let file = done.and_then(|done| done.artifacts.first());
                (self.env.selected).push((name.to_owned(), file.map(|(_, digest)| digest.hex().digits(64).into())));
            }
            _ => {}
        }
    }

    fn unkeyed(&mut self, name: &str, value: Option<&str>) {
        self.env.selected.push((name.to_owned(), value.map(OsString::from)));
    }

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.resolved.found(run)
    }
}

/// What a compile gets, for the project file of an editor.
pub(super) struct Compiled {
    /// Each `--cfg` value, in order.
    pub(super) cfg: Vec<OsString>,
    pub(super) env: Vec<(OsString, OsString)>,
    pub(super) dir: PathBuf,
}

/// The sink of [`Exec::compile`].
struct Compiling<'e> {
    resolved: Resolved<'e>,
    cfg: Vec<OsString>,
    /// Whether the last argument was `--cfg`.
    after: bool,
}

impl Sink for Compiling<'_> {
    fn program(&mut self, _: Arg<'_>) {}

    fn dir(&mut self, dir: Arg<'_>) {
        self.resolved.dir(dir);
    }

    fn arg(&mut self, arg: Arg<'_>) {
        if std::mem::take(&mut self.after) {
            self.cfg.push(self.resolved.text(arg));
        }
        self.after = arg == Arg::Text("--cfg");
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        match value {
            // Only a test request places these programs. A previous test can leave a different file at the same path.
            Arg::At {
                at: Symbol::Exe(_) | Symbol::File(_),
                ..
            } => {}
            Arg::At {
                at: Symbol::Output(action) | Symbol::Link(action) | Symbol::Taken(action),
                ..
            } if self.resolved.exec.dir(action as usize).is_none() => {}
            _ => self.resolved.var(name, value),
        }
    }

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.resolved.found(run)
    }
}

/// The argument file that the command line `args` takes, in `operation`: its path and its text. A command line takes
/// one on Windows, and elsewhere when it is longer than [`LINE`], if each argument is one line of text. `args` then
/// names the file.
pub(super) fn argument_file(operation: &Operation, args: &mut Vec<OsString>) -> Option<(PathBuf, String)> {
    if !cfg!(windows) && args.iter().map(|arg| arg.len() + 1).sum::<usize>() <= LINE {
        return None;
    }
    let lines: Option<Vec<&str>> = (args.iter())
        .map(|arg| arg.to_str().filter(|arg| !arg.contains('\n')))
        .collect();
    let text = lines?.join("\n");
    let path = operation.file("args");
    let mut at = OsString::from("@");
    at.push(&path);
    *args = vec![at];
    Some((path, text))
}

/// Whether the compile whose output directory is `dir` ran on its own copy of `OUT_DIR` ([`Exec::own`]). It blocks.
fn owns(store: &Store, dir: &str) -> bool {
    store.path(dir).join(OWN).is_dir()
}

/// The bytes of a setting that the tracer holds as one path (`PATH` in `tracer/src/record.rs`).
const LACKED: usize = 4096;

/// Whether the environment `env` of a process holds the variable `name`.
fn holds(env: &[(OsString, OsString)], name: &str) -> bool {
    env.iter()
        .any(|(key, _)| key.to_str().is_some_and(|key| process::same_variable(key, name)))
}

/// The write rule of a run, for what the rule refused it.
struct Rule {
    script: bool,
    /// The prefix of the records of its trace.
    trace: PathBuf,
    writes: Vec<PathBuf>,
    /// The directories that the rule keeps. With none, it keeps each path outside `writes`.
    kept: Vec<PathBuf>,
    /// Whether the run has the `OUT_DIR` that the build script left. A proc macro can ignore that the rule refused its
    /// write there, so a run that passes also reads its trace.
    shares: bool,
}

impl Rule {
    /// Each path that the rule of a run refused it, when the run failed or `shares`, and each variable that its code asked
    /// for and that its environment `env` lacks ([`Ran::missing`]).
    async fn denied(
        runtime: &rt::Context,
        rule: Option<Self>,
        ended: &Result<ProcessResult, Diagnostic>,
        env: Vec<(OsString, OsString)>,
    ) -> (Vec<PathBuf>, Vec<(String, bool)>) {
        let failed = (ended.as_ref()).is_ok_and(|result| result.status != process::Status::Exited(0));
        let Some(rule) = rule.filter(|rule| failed || rule.shares && ended.is_ok()) else {
            return (Vec::new(), Vec::new());
        };
        let budget = runtime.buffers().clone();
        let read = move || {
            let mut missing: BTreeMap<String, bool> = BTreeMap::new();
            let paths = trace::refused(&rule.trace, !rule.script, &budget, |name, late| {
                if let Some(only) = missing.get_mut(name) {
                    *only &= late;
                } else if !holds(&env, name) {
                    missing.insert(name.to_owned(), late);
                }
            });
            (refused(paths, &rule.writes, &rule.kept), missing.into_iter().collect())
        };
        runtime.read_trace(read).await
    }
}

/// The real path of `path`, or `path` when its directory is gone.
pub(super) fn resolved(path: &Path) -> PathBuf {
    crate::sys::fs::real_name(path).unwrap_or_else(|| path.to_path_buf())
}

/// Each path of `paths` whose real path is below no directory of `writes`, which the write rule of an action lets it
/// write ([`ProcessSpec::writes`]): the kernel refused its write for the rule. The rights of a path below them refused
/// it. A rule that keeps only the directories of `kept`, as that of Windows keeps the store and that of a draft keeps the
/// saved workspace, refuses no path outside them either. The kernel checks the real path, so a path into the output
/// directory can lead through a link into a tree of the store. With no rule, the kernel refused none.
pub(super) fn refused(mut paths: Vec<PathBuf>, writes: &[PathBuf], kept: &[PathBuf]) -> Vec<PathBuf> {
    if paths.is_empty() || writes.is_empty() && kept.is_empty() || !process::contains() {
        return Vec::new();
    }
    let [writes, kept] = [writes, kept].map(|dirs| dirs.iter().map(|dir| resolved(dir)).collect::<Vec<PathBuf>>());
    let mut outside = FastSet::default();
    paths.retain(|path| {
        let path = resolved(path);
        (kept.is_empty() || kept.iter().any(|dir| path.starts_with(dir)))
            && !writes.iter().any(|dir| path.starts_with(dir))
            && outside.insert(path)
    });
    paths
}

/// The other file of the module file `name`, which rustc also looks for: `a/m/mod.rs` for `a/m.rs`, and `a/m.rs` for
/// `a/m/mod.rs`. The separator before the last name stays. `None` for a name that is no Rust source.
fn twin(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".rs")?;
    let (dir, file) = stem.rsplit_once(['/', '\\']).unwrap_or(("", stem));
    let separator = (stem.chars().rev()).find(|c| matches!(c, '/' | '\\')).unwrap_or('/');
    match file {
        "mod" if dir.is_empty() => None,
        "mod" => Some(format!("{dir}.rs")),
        _ => Some(format!("{stem}{separator}mod.rs")),
    }
}

/// SR5002: the file at `path`, which a run wrote, does not read for `reason`.
pub(super) fn unreadable(path: &Path, reason: &dyn std::fmt::Display) -> Failed {
    vec![Diagnostic::error(
        "SR5002",
        format!("the store failed: cannot read `{}`: {reason}", path.display()),
    )]
}

/// What the dep-info of rustc at `path` holds. The scheduler takes it outside its lane, where a wait for a slot of the
/// runtime can last for ever. So this read of a small file, which rustc just wrote, takes no slot.
pub(super) fn dep_info(path: &Path) -> Result<depinfo::DepInfo, Failed> {
    let text = std::fs::read_to_string(path).map_err(|error| unreadable(path, &error))?;
    depinfo::parse(&text).ok_or_else(|| unreadable(path, &"it is not dep-info"))
}

/// A sink that gives each symbol its path on this machine: the invocation that runs.
struct Resolved<'e> {
    exec: &'e Exec<'e>,
    /// Rustdoc arguments use the physical path. Environment paths must match the source of the private OUT_DIR copy.
    argument_store: &'e Store,
    names: &'e Interner,
    unit: usize,
    out: &'e Path,
    slot: Option<&'e Slot>,
    program: PathBuf,
    dir: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
}

impl Resolved<'_> {
    fn text(&self, value: Arg<'_>) -> OsString {
        self.text_in(value, &self.exec.store)
    }

    fn text_in(&self, value: Arg<'_>, store: &Store) -> OsString {
        match value {
            Arg::Text(text) => OsString::from(text),
            Arg::At { before, at, after } => {
                let mut text = OsString::from(before);
                text.push(
                    self.exec
                        .path((self.names, self.unit), at, (store, self.out), self.slot, after),
                );
                text
            }
        }
    }
}

/// The text after a symbol. Text that starts with `/` is a path suffix. Lowering uses `/` separators. Windows
/// converts them to backslashes, as Cargo passes paths.
pub(super) fn native(after: &str) -> std::borrow::Cow<'_, str> {
    match cfg!(windows) && after.starts_with('/') {
        true => after.replace('/', "\\").into(),
        false => after.into(),
    }
}

impl Sink for Resolved<'_> {
    fn program(&mut self, program: Arg<'_>) {
        self.program = PathBuf::from(self.text(program));
    }

    fn dir(&mut self, dir: Arg<'_>) {
        self.dir = PathBuf::from(self.text(dir));
    }

    /// The closure repeats the option before it for each directory after the first: `-L dependency=a -L
    /// dependency=b`.
    fn arg(&mut self, arg: Arg<'_>) {
        let Arg::At {
            before,
            at: Symbol::Closure(unit),
            after,
        } = arg
        else {
            let text = self.text_in(arg, self.argument_store);
            self.args.push(text);
            return;
        };
        let after = native(after);
        let argument = |dir: &Path| {
            let mut text = OsString::from(before);
            text.push(dir);
            text.push(&*after);
            text
        };
        if let Some(dir) = self.slot.and_then(|slot| slot.libraries.as_deref()) {
            self.args.push(argument(dir));
            return;
        }
        let option = self.args.len().checked_sub(1);
        let libraries = self.exec.units.libraries(unit.index());
        let dirs = libraries.iter().filter_map(|library| self.exec.dir(library.index()));
        for (index, dir) in dirs.enumerate() {
            if index > 0 {
                self.args
                    .push(option.map(|at| self.args[at].clone()).unwrap_or_default());
            }
            self.args.push(argument(&self.argument_store.path(dir)));
        }
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        let value = self.text(value);
        self.env.push((OsString::from(name), value));
    }

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.exec.found(run)
    }
}

#[cfg(test)]
mod stop_tests {
    use std::{
        future::Future,
        pin::pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll, Wake, Waker},
    };

    use super::Stop;

    /// A stop wakes its latest waiter and stays ready. A missing wake or a stale waker violates this contract.
    /// The two poll tasks supply wake counters. Only the last counter must advance, once.
    #[test]
    fn a_stop_wakes_its_latest_waiter_and_stays_ready() {
        #[derive(Default)]
        struct Wakes(AtomicUsize);

        impl Wake for Wakes {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let first = Arc::new(Wakes::default());
        let last = Arc::new(Wakes::default());
        let wakers = [Waker::from(first.clone()), Waker::from(last.clone())];
        let stop = Stop::default();
        let mut waiting = pin!(stop.wait());
        for waker in &wakers {
            assert_eq!(waiting.as_mut().poll(&mut Context::from_waker(waker)), Poll::Pending);
        }
        stop.set();
        assert_eq!(first.0.load(Ordering::Relaxed), 0);
        assert_eq!(last.0.load(Ordering::Relaxed), 1);
        let mut cx = Context::from_waker(&wakers[1]);
        assert_eq!(waiting.as_mut().poll(&mut cx), Poll::Ready(()));
        stop.set();
        assert_eq!(last.0.load(Ordering::Relaxed), 1);
        assert_eq!(pin!(stop.wait()).as_mut().poll(&mut cx), Poll::Ready(()));
    }
}
