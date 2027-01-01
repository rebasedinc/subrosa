//! A test checks the result that history names. Its invocation binds the launch. Its observations bind runtime inputs.
//! An exclusion or a repeated pass without a result can save a trace. Neither can supply a pass.
//! Tests can change each other's fixtures, so their runtime samples never enter the build query graph.

use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    action::Exec,
    runner::{Case, RunUnit},
    trace,
};
use crate::{
    digest::{B3, Domain, Encoder},
    engine::{
        Cx,
        inputs::{DENIED, NOTED, kind_value, rights},
    },
    format::{native, state},
    model::hash::{FastMap, FastSet},
    store::{self, Look, Observed, Operation, Purity, Recorded, Store},
    sys::{
        fs::{EntryKind, Metadata, Tuple},
        process::{ProcessSpec, same_variable},
        rt,
    },
};

/// The name that an observed set gives the whole environment of a case. No variable has an empty name.
const ENVIRONMENT: &str = "";

/// A test can return early when an instruction is absent. No file trace reports that decision.
/// Sample the parallelism of the process, independent of the job limit or an inherited jobserver.
pub(super) fn processor() -> Option<B3> {
    let cpu = rscrypto::platform::get();
    if cpu.arch == rscrypto::platform::Arch::Other {
        return None;
    }
    let mut key = Encoder::new(Domain::Fingerprint);
    key.str(std::env::consts::ARCH);
    for word in cpu.caps.words() {
        key.u64(word);
    }
    key.count(std::thread::available_parallelism().ok()?.get());
    Some(key.finish())
}

/// Keys the launch context, the binary with its harness and runner, and each argument that the test can read.
pub(super) fn first<'a>(
    context: &B3,
    inventory: &str,
    args: &'a [OsString],
    selected: impl Iterator<Item = &'a OsStr> + Clone,
) -> B3 {
    let mut e = Encoder::new(Domain::Case);
    e.digest(context);
    e.str(inventory);
    e.count(args.len() + selected.clone().count());
    for arg in args.iter().map(OsString::as_os_str).chain(selected) {
        e.bytes(&native::bytes(arg));
    }
    e.finish()
}

/// Each request of the run units for the tracer of their cases, with the run unit that asks, in the order that it came.
/// The scheduler answers each in its lane.
pub(super) type Requests = std::cell::RefCell<Vec<(usize, rt::Sender<Option<Traced>>)>>;

/// What a traced case needs: the tracer, the operation whose directory holds its records and whose records it writes,
/// and the root and the top of its checkout, which name each path of a trace (`trace::name`).
#[derive(Clone)]
pub(super) struct Traced {
    pub(super) tracer: Arc<trace::Tracer>,
    pub(super) operation: Arc<Operation>,
    pub(super) root: PathBuf,
    pub(super) top: Option<PathBuf>,
    /// Whether rustdoc compiles and starts the cases.
    pub(super) doctest: bool,
    /// A seed can require tracing even when the command forbids reuse.
    pub(super) forced: Option<Reason>,
}

/// Stable identifiers for recorded decisions. The display text can change independently.
macro_rules! reasons {
    ($($name:ident => $id:literal, $label:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub(crate) enum Reason { $($name,)* }

        impl Reason {
            pub(crate) fn id(self) -> &'static str {
                match self { $(Self::$name => $id,)* }
            }

            pub(crate) fn label(self) -> &'static str {
                match self { $(Self::$name => $label,)* }
            }

            pub(crate) fn read(id: &str) -> Option<Self> {
                match id { $($id => Some(Self::$name),)* _ => None }
            }
        }
    };
}

reasons! {
    Pass => "pass", "Saved a passing result";
    Eligible => "eligible", "Eligible for reuse";
    Reused => "reused", "Reused the saved pass";
    Verify => "verification", "Ran to verify the saved pass";
    Unchecked => "not-checked", "Did not check the previous result";
    History => "missing-history", "No prior result in history";
    BadHistory => "invalid-history", "History did not validate";
    Missing => "missing-result", "Saved result unavailable";
    Invalid => "invalid-result", "Invalid result record";
    NoResult => "no-result", "No saved result";
    Context => "context-changed", "Executable or execution context changed";
    Checkout => "other-checkout", "Saved result serves another checkout only";
    File => "file-changed", "File contents changed";
    Directory => "directory-changed", "Directory listing changed";
    Metadata => "metadata-changed", "File metadata or presence changed";
    Program => "program-changed", "Program search or library changed";
    Variable => "variable-changed", "Environment variable changed";
    Environment => "environment-changed", "Whole environment changed";
    Clock => "realtime-clock", "Read the realtime clock";
    Entropy => "host-entropy", "Requested host entropy";
    Child => "unobserved-child", "Child process produced no complete trace";
    Network => "external-socket", "Socket could reach outside the process tree";
    Write => "external-write", "Wrote outside the private directory";
    Leak => "process-leak", "Process survived the test";
    Incomplete => "incomplete-trace", "Incomplete trace";
    Drift => "input-drift", "Input changed during execution";
    Recent => "recent-change", "Input or parent directory changed during execution";
    Observation => "observation-error", "Could not observe an input";
    Storage => "storage-error", "Could not read or save the record";
    Failure => "failed", "Test failed";
    Flaky => "flaky", "Outcomes disagreed for the same inputs";
    Timeout => "timeout", "Saved duration exceeds the current timeout";
    Seed => "seed", "Requested seed differs";
    Shared => "shared-process", "Cases lack a common process result";
    Disabled => "disabled", "Project disabled reuse";
    Capture => "no-capture", "Requested fresh test output";
    Coverage => "coverage", "Collecting coverage";
    Draft => "draft", "Checking an unsaved edit";
    Affected => "affected", "Affected selection requires fresh execution";
    Mode => "execution-mode", "This execution mode requires a fresh process";
    Untraced => "untraced", "Ran without a new trace";
    Ignored => "ignored", "Harness ignored the test";
    Stopped => "unstarted", "Test did not start";
    Omitted => "omitted", "Compile-fail inputs unchanged";
}

/// Names added, removed and changed, in that order. A common miss shares these lists across cases.
pub(crate) type Changes = [Vec<String>; 3];

/// A reason, with what the trace names as its cause: a program, a path or an address.
pub(super) type Why = (Reason, Option<Arc<str>>);

/// `why` in words.
pub(super) fn said((reason, cause): Why) -> String {
    match cause {
        Some(cause) => format!("{}: {cause}", reason.label()),
        None => reason.label().to_owned(),
    }
}

/// Why a test that needs a trace runs with none.
pub(super) fn untraced() -> Why {
    (Reason::Incomplete, Some("subrosa could not start its tracer".into()))
}

/// What qualified before execution, why a process ran, and what the new outcome permits.
#[derive(Clone, Debug)]
pub(crate) struct Decision {
    /// The launch of a traced pass that saved no result. This key cannot supply a pass.
    pub(super) launch: Option<B3>,
    pub(crate) recorded: Option<Reason>,
    pub(crate) previous: Reason,
    pub(crate) execution: Reason,
    pub(crate) result: Reason,
    pub(crate) input: Option<Box<str>>,
    /// The cause of `result`, or that of `recorded` when no trace replaced it.
    pub(super) cause: Option<Arc<str>>,
    pub(crate) changes: Option<Arc<Changes>>,
}

impl Decision {
    /// The outcome of the execution permits what `why` says. A run with no trace keeps the cause of the last one.
    pub(super) fn end(&mut self, (result, cause): Why) {
        self.result = result;
        if result != Reason::Untraced {
            self.cause = cause;
        }
    }

    pub(super) fn forced(reason: Reason) -> Self {
        Self {
            launch: None,
            recorded: None,
            previous: Reason::Unchecked,
            execution: reason,
            result: reason,
            input: None,
            cause: None,
            changes: None,
        }
    }

    fn miss(reason: Reason, recorded: Option<Reason>, input: Option<Box<str>>) -> Self {
        Self {
            launch: None,
            recorded,
            previous: reason,
            execution: reason,
            result: Reason::Untraced,
            input,
            cause: None,
            changes: None,
        }
    }
}

impl From<Reason> for Decision {
    fn from(reason: Reason) -> Self {
        Self::miss(reason, None, None)
    }
}

/// History names either a full result or a launch that passed without a result.
/// Only a full result can supply a pass or attest to any input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Saved(B3),
    Launch { first: B3, why: Why, repeated: bool },
}

/// One lookup for a case, a shared process or a rustdoc list.
pub(super) struct Check {
    pub(super) first: B3,
    pub(super) history: Result<Key, Reason>,
    pub(super) explain: bool,
    pub(super) timeout: Option<std::time::Duration>,
}

/// The work remaining after checking history and the observed inputs.
pub(super) enum Verdict {
    Reuse(Origin, Option<crate::format::team::Cases>),
    Verify(Origin, Observed),
    Trace,
    Run,
}

/// The verified record of a reused pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The full key of the pass: its first key and each observed input with its value.
    pub key: B3,
    /// Whether the pass came from the team store.
    pub team: bool,
    /// Seconds since the Unix epoch when the local run or the import began.
    pub time: u64,
    /// The microseconds of the processes of that run.
    pub micros: u64,
}

impl Origin {
    pub(crate) fn source(&self) -> &'static str {
        if self.team { "team store" } else { "this machine" }
    }
}

/// A leak takes precedence over a clock read. Only complete input evidence can enter the result store.
pub(super) fn why(trace: &trace::Trace, leaked: bool) -> Option<Why> {
    if leaked {
        return Some((Reason::Leak, None));
    }
    let (reason, cause) = match &trace.purity {
        Purity::Impure(cause) if trace.drifted(&[]).is_some() => (Reason::Drift, Some(cause)),
        Purity::Impure(cause) if trace.missing_child => (Reason::Child, Some(cause)),
        Purity::Impure(cause) => (Reason::Incomplete, Some(cause)),
        Purity::Local(cause) if trace.external_socket => (Reason::Network, Some(cause)),
        Purity::Local(cause) => (Reason::Write, Some(cause)),
        Purity::ToolBound => (Reason::Child, None),
        Purity::Tracked if trace.clock => (Reason::Clock, None),
        Purity::Tracked if trace.entropy => (Reason::Entropy, None),
        Purity::Tracked => return None,
    };
    Some((reason, cause.map(|cause| cause.as_str().into())))
}

/// Exclusions use separate invocations. A pass can never collide with an exclusion for identical inputs.
fn invocation(first: B3, reason: Reason) -> B3 {
    if matches!(reason, Reason::Eligible | Reason::Pass) {
        return first;
    }
    let mut e = Encoder::new(Domain::Case);
    e.digest(&first);
    e.str(reason.id());
    e.finish()
}

/// Whether the result `key` is a pass that the next CI job can reuse. A pass that keys the whole environment holds in no
/// other job when `named`, a variable that names this job, is there.
pub(super) fn stands(store: &Store, key: &B3, named: bool) -> bool {
    store.read_result(key).ok().flatten().is_some_and(|record| {
        let whole = matches!(record.observed.env.first(), Some((name, _)) if name == ENVIRONMENT);
        let pass = match &record.purity {
            Purity::Tracked => true,
            Purity::Local(id) => id == Purity::WORKSPACE,
            _ => false,
        };
        record.dir.is_empty() && pass && !(named && whole)
    })
}

/// Check the published key before reading any path named by a stored result.
fn saved(
    store: &Store,
    workspace: &str,
    key: B3,
    first: B3,
    signed: Option<B3>,
    timeout: Option<std::time::Duration>,
) -> Result<(Origin, Observed, Reason), Decision> {
    let record = store.result_record(&key).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => Reason::Missing,
        io::ErrorKind::InvalidData => Reason::Invalid,
        _ => Reason::Storage,
    })?;
    let (owner, record) = record.ok_or(Reason::Invalid)?;
    let (reason, other) = match &record.purity {
        Purity::Tracked => (Reason::Pass, Reason::Invalid),
        Purity::Local(id) if id == Reason::Clock.id() => (Reason::Clock, Reason::Checkout),
        Purity::Local(id) if id == Reason::Entropy.id() => (Reason::Entropy, Reason::Checkout),
        Purity::Local(id) if id == Purity::WORKSPACE => (Reason::Pass, Reason::Checkout),
        _ => return Err(Reason::Invalid.into()),
    };
    if !record.dir.is_empty() || record.publication_key(&owner, workspace) != Some(key) {
        return Err(other.into());
    }
    if owner != invocation(first, reason) && !(reason == Reason::Pass && signed == Some(owner)) {
        return Err(Decision::miss(Reason::Context, Some(reason), None));
    }
    if reason == Reason::Pass && timeout.is_some_and(|limit| std::time::Duration::from_micros(record.duration) >= limit)
    {
        return Err(Decision::miss(Reason::Timeout, Some(reason), None));
    }
    let time = store::began(&record.operation)
        .and_then(|ns| u64::try_from(ns / 1_000_000_000).ok())
        .ok_or(Reason::Invalid)?;
    Ok((
        Origin {
            key,
            team: signed == Some(owner),
            time,
            micros: record.duration,
        },
        record.observed,
        reason,
    ))
}

/// A failed read supplies no sample. An absent input supplies a sample with no digest.
type Samples = FastMap<Look, FastMap<OsString, Option<Option<B3>>>>;

/// Only these names point to the private directory. Other temporary variables pass through unchanged.
pub(super) const TEMPORARY: &[&str] = if cfg!(windows) { &["TMP", "TEMP"] } else { &["TMPDIR"] };

fn temporary(name: &str) -> bool {
    TEMPORARY.iter().any(|key| same_variable(name, key))
}

/// A traced test gets its own directory and an empty wrapper.
pub(super) fn private_variable(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| same_variable(name, "RUSTC_WRAPPER") || temporary(name))
}

/// Fingerprint the ordered environment of a process, including empty and non-UTF-8 values.
pub(super) fn block<'a>(entries: impl Iterator<Item = (&'a OsStr, impl AsRef<OsStr>)>) -> B3 {
    let mut key = Encoder::new(Domain::Fingerprint);
    for (name, value) in entries {
        key.bytes(&native::bytes(name));
        key.bytes(&native::bytes(value.as_ref()));
    }
    key.finish()
}

/// Binds each fingerprint to its name. A note also binds it to its complete environment.
fn fingerprint(salt: &str, name: &str, value: &OsStr) -> B3 {
    let mut key = Encoder::new(Domain::Fingerprint);
    key.str(salt);
    key.str(name);
    key.bytes(&native::bytes(value));
    key.finish()
}

/// Only the launch inputs can outlive a lookup batch. Each fresh execution needs new filesystem samples.
pub(super) struct Environment {
    root: PathBuf,
    /// The checkout of the root. A pass serves each checkout, so its keys name the paths there from the root, and
    /// [`Environment::marked`] takes this path out of each text.
    checkout: PathBuf,
    workspace: Arc<str>,
    temporary: PathBuf,
    whole: OnceCell<B3>,
    noted: Cell<bool>,
    named: RefCell<Variables>,
    team: Option<(Arc<store::team::Team>, B3, Arc<Operation>)>,
}

type Variables = FastMap<String, Option<B3>>;

impl Environment {
    pub(super) fn new(exec: &Exec<'_>, unit: Option<RunUnit>) -> Self {
        let top = exec.checkout.get().and_then(Option::as_ref);
        Self {
            root: exec.root.clone(),
            checkout: top.unwrap_or(&exec.root).clone(),
            workspace: exec.test_workspace(),
            temporary: std::env::temp_dir(),
            whole: OnceCell::new(),
            noted: Cell::new(false),
            named: RefCell::default(),
            team: unit.and_then(|unit| {
                let policy = exec.team.as_ref().filter(|policy| !policy.offline)?;
                let scope = exec.test_scope(unit)?;
                Some((Arc::clone(&policy.remote), scope, Arc::clone(exec.operation.as_ref()?)))
            }),
        }
    }

    fn name(&self, path: &Path) -> OsString {
        trace::name((&self.root, Some(&self.checkout)), path)
    }

    /// The first argument of the test binary of `spec`: its path from the directory where it starts. An absolute path
    /// would tell each test where its checkout is, and no trace shows a read of it. `None` keeps the path of the
    /// program: outside the checkout, in a directory that a link names, and on Windows, where the standard library
    /// gives no other.
    pub(super) fn argument(&self, spec: &ProcessSpec) -> Option<OsString> {
        let inside = |path: &Path| path.starts_with(&self.checkout);
        let real = || crate::sys::fs::real(&spec.dir).is_ok_and(|dir| dir == spec.dir);
        (cfg!(unix) && inside(&spec.program) && inside(&spec.dir) && real())
            .then(|| trace::name((&spec.dir, Some(&self.checkout)), &spec.program))
    }

    /// The launch inputs common to the cases of a run unit: the observation version, the toolchain, and the program,
    /// the directory, and the arguments of the process. A case keys the variables that it read or the whole environment
    /// when any image could read it directly ([`Inputs::values`]). Each checkout gives one key: a path there takes its
    /// name from the root, also in the arguments of rustdoc, which starts each `doctest`.
    pub(super) fn context(&self, (toolchain, cpu): (&B3, Option<&B3>), spec: &ProcessSpec, doctest: bool) -> B3 {
        let mut e = Encoder::new(Domain::Case);
        // A pass recorded under another version of the key can describe another run.
        e.u32(4);
        e.u64(crate::format::trace::OBSERVATION);
        e.digest(toolchain);
        e.option(cpu, |e, digest| e.digest(digest));
        e.bytes(&native::bytes(&self.name(&spec.program)));
        e.bytes(&native::bytes(&self.name(&spec.dir)));
        e.option(spec.name.is_none().then_some(&spec.program), |e, path| {
            e.bytes(&native::bytes(path.as_os_str()));
        });
        e.seq(&spec.args, |e, arg| match doctest {
            true => e.bytes(&native::bytes(&self.marked(arg))),
            false => e.bytes(&native::bytes(arg)),
        });
        e.finish()
    }

    /// `text` with a zero byte in the place of the checkout in each path. No argument and no variable can hold that byte.
    /// A path starts the text or follows `:` or `=`.
    fn marked(&self, text: &OsStr) -> OsString {
        let (text, checkout) = (native::bytes(text), native::bytes(self.checkout.as_os_str()));
        let mut marked = Vec::with_capacity(text.len());
        for path in text.split_inclusive(|byte| b":=".contains(byte)) {
            match path.strip_prefix(&checkout[..]) {
                Some(rest) if matches!(rest.first(), None | Some(b'/' | b':')) => {
                    marked.push(0);
                    marked.extend_from_slice(rest);
                }
                _ => marked.extend_from_slice(path),
            }
        }
        (native::name(&marked).expect("a zero byte splits no character")).into_owned()
    }

    /// Whether a shell and a program that lists its variables read the path of the checkout as one plain word. On Linux
    /// no hook sees such a program, so a pass in a directory such as `my app` says nothing of another checkout.
    fn plain(&self) -> bool {
        let plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"/._-".contains(byte);
        native::bytes(self.checkout.as_os_str()).iter().all(plain)
    }

    pub(super) fn inputs<'a>(&'a self, spec: &'a ProcessSpec) -> Inputs<'a> {
        Inputs {
            environment: self,
            env: &spec.env,
            cases: None,
        }
    }
}

/// The immutable variables of the launch, after the project, runner and harness supplied their settings.
#[derive(Clone, Copy)]
pub(super) struct Inputs<'i> {
    env: &'i [(OsString, OsString)],
    environment: &'i Environment,
    pub(super) cases: Option<&'i [(String, Case)]>,
}

impl Inputs<'_> {
    /// A signed pass supplies missing history. The same validator checks local and signed inputs before reuse.
    pub(super) async fn candidates(
        &self,
        runtime: &rt::Context,
        store: &Store,
        mut checks: Vec<Check>,
        mode: (bool, bool, bool),
    ) -> io::Result<Vec<(Decision, Verdict)>> {
        let Some((team, scope, operation)) = &self.environment.team else {
            return Ok(self.check(runtime, store, checks, mode).await);
        };
        let mut remote = Vec::new();
        if mode == (false, false, false) && team.stage.is_none() {
            // Bound the number of outstanding notes per binary as for a blob upload.
            for (part, group) in checks.chunks_mut(4).enumerate() {
                let reads = group.iter().map(|check| async move {
                    if !matches!(check.history, Err(Reason::History | Reason::Missing | Reason::NoResult)) {
                        return Ok(None);
                    }
                    let signed = store::key(scope, &check.first);
                    let Some((effects, micros, measured)) = team.pass(runtime, &signed).await? else {
                        return Ok(None);
                    };
                    if self.cases.is_some() != effects.cases.is_some() {
                        return Err(crate::format::team::invalid());
                    }
                    let observed = effects.inputs;
                    let key = store::key(&signed, &observed.digest());
                    let (held, op) = (store.clone(), Arc::clone(operation));
                    runtime
                        .blocking(0, move || {
                            let record = Recorded::without_output(&op, observed, Purity::Tracked, micros);
                            op.record(&held, (&key, &signed), record)
                        })
                        .await?;
                    Ok::<_, io::Error>(Some((key, measured, effects.cases)))
                });
                for (at, result) in rt::all(reads.collect()).await.into_iter().enumerate() {
                    if let Some((key, measured, cases)) = result? {
                        group[at].history = Ok(Key::Saved(key));
                        remote.push((part * 4 + at, measured, cases));
                    }
                }
            }
        }
        let mut results = self.check(runtime, store, checks, mode).await;
        for (at, measured, cases) in remote {
            if let Verdict::Reuse(_, inventory) = &mut results[at].1 {
                *inventory = cases;
                *team.passes.lock() += measured;
            }
        }
        Ok(results)
    }

    fn variable(&self, name: &str) -> Option<&OsStr> {
        if temporary(name) {
            return Some(self.environment.temporary.as_os_str());
        }
        self.env
            .iter()
            .find(|(key, _)| key.to_str().is_some_and(|key| same_variable(key, name)))
            .map(|(_, value)| value.as_os_str())
    }

    /// A process can inspect the complete block, including PATH, without a call to getenv.
    /// Each private directory has a stable parent. Its suffix belongs to one execution.
    fn entries(&self) -> impl Iterator<Item = (&OsStr, OsString)> {
        self.env
            .iter()
            .filter_map(|(name, value)| (!private_variable(name)).then_some((name.as_os_str(), value.as_os_str())))
            .chain(
                TEMPORARY
                    .iter()
                    .map(|name| (OsStr::new(name), self.environment.temporary.as_os_str())),
            )
            .map(|(name, value)| (name, self.environment.marked(value)))
    }

    fn whole(&self) -> B3 {
        *self.environment.whole.get_or_init(|| block(self.entries()))
    }

    fn named(&self, name: &str, known: &mut Variables) -> Option<B3> {
        if !known.contains_key(name) {
            let digest = self.variable(name).map(|value| fingerprint("", name, value));
            known.insert(name.to_owned(), digest);
        }
        known[name]
    }

    /// The block holds no path of the checkout. So a variable that the process read by its name, and that holds such a
    /// path, keeps its exact value beside the block.
    fn values(&self, trace: &mut trace::Trace) -> Vec<(String, Option<B3>)> {
        let environ = trace.asked.environ;
        let holds = |name: &str| {
            self.variable(name)
                .is_some_and(|value| self.environment.marked(value) != value)
        };
        let mut known = self.environment.named.borrow_mut();
        let mut values: Vec<_> = trace
            .variables
            .drain()
            .filter(|name| !name.is_empty() && !same_variable(name, "RUSTC_WRAPPER") && (!environ || holds(name)))
            .map(|name| {
                let value = self.named(&name, &mut known);
                (name, value)
            })
            .chain(environ.then(|| (ENVIRONMENT.to_owned(), Some(self.whole()))))
            .collect();
        values.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        values
    }

    /// One optional note per environment, outside every case record. The store checks its key and checksum.
    fn note(&self) -> Option<(String, Vec<u8>)> {
        let digest = self.whole().hex();
        let digest = digest.digits(64);
        let entries = self
            .entries()
            .map(|(name, value)| Some((name.to_str()?, value)))
            .collect::<Option<Vec<_>>>()?;
        let bytes = state::bounded(Vec::new(), store::ENVIRONMENT_BOUND, |w| {
            w.seq(&entries, |w, (name, value)| {
                w.str(name);
                w.digest(&fingerprint(digest, name, value));
            });
        })?;
        Some((digest.to_owned(), bytes))
    }

    /// Only a proven miss reaches this comparison. No missing or damaged note changes the verdict.
    async fn changes(&self, runtime: &rt::Context, store: &Store, old: B3) -> Option<Arc<Changes>> {
        let digest = old.hex();
        let digest = digest.digits(64);
        let key = digest.to_owned();
        let store = store.clone();
        let bytes = runtime
            .blocking(store::ENVIRONMENT_BOUND, move || {
                store.note(store::Notes::Environment, &key)
            })
            .await?;
        let mut reader = state::Decoder::new(&bytes);
        let mut was = FastMap::default();
        for _ in 0..reader.count()? {
            let name = reader.str()?;
            if !crate::sys::process::variable_name(name) || was.insert(name, reader.digest()?).is_some() {
                return None;
            }
        }
        if !reader.rest().is_empty() {
            return None;
        }
        let mut changes = Changes::default();
        let [added, removed, changed] = &mut changes;
        for (name, value) in self.entries() {
            let name = name.to_str()?;
            match was.remove(name) {
                Some(tag) if tag == fingerprint(digest, name, &value) => {}
                Some(_) => changed.push(name.to_owned()),
                None => added.push(name.to_owned()),
            }
        }
        removed.extend(was.into_keys().map(str::to_owned));
        for names in &mut changes {
            names.sort_unstable();
        }
        changes.iter().any(|names| !names.is_empty()).then(|| Arc::new(changes))
    }

    /// Named observations distinguish an absent variable from an empty value without a diagnostic note.
    fn named_miss(&self, observed: &Observed, reason: Reason) -> Option<Decision> {
        let mut known = self.environment.named.borrow_mut();
        let mut miss = None;
        for (name, old) in observed.env.iter().filter(|(name, _)| name != ENVIRONMENT) {
            let value = self.named(name, &mut known);
            if value != *old {
                let (_, [added, removed, changed]) = miss.get_or_insert_with(|| (name, Changes::default()));
                match (old, value) {
                    (None, _) => added.push(name.clone()),
                    (_, None) => removed.push(name.clone()),
                    _ => changed.push(name.clone()),
                }
            }
        }
        let (name, changes) = miss?;
        let mut decision = Decision::miss(Reason::Variable, Some(reason), Some(name.as_str().into()));
        decision.changes = Some(Arc::new(changes));
        Some(decision)
    }

    /// Sample each distinct observation once before this batch starts any test process.
    async fn observe<'p>(
        &self,
        (runtime, store): (&rt::Context, &Store),
        paths: impl Iterator<Item = (&'p OsString, Look)>,
    ) -> Samples {
        let mut seen = FastSet::default();
        let mut wanted = Vec::new();
        let mut search = false;
        for (name, look) in paths {
            let look = sample(look);
            if seen.insert((name, look)) {
                wanted.push((name.clone(), look));
                search |= look == Look::Search;
            }
        }
        drop(seen);
        let mut known = Samples::default();
        if wanted.is_empty() {
            return known;
        }
        let reader = Reader {
            root: self.environment.root.clone(),
            dirs: if search {
                self.variable("PATH").unwrap_or_default().to_owned()
            } else {
                OsString::new()
            },
        };
        let read = move |(name, look): (OsString, Look)| {
            let state = reader.state(&name, look).ok();
            (name, look, state)
        };
        let read = each_read((runtime, "observed inputs"), wanted, read).await;
        let notes = store.root().join(crate::sys::fs::DIGEST_NOTES);
        let mut read = read.into_iter();
        while !read.as_slice().is_empty() {
            let mut jobs = Vec::new();
            for (name, look, state) in read.by_ref().take(READS) {
                let value = match state {
                    Some(State::File(file, tuple)) => {
                        let noted = (tuple.2 >= NOTED).then(|| notes.clone());
                        jobs.push(async move {
                            let digest = runtime.digest(file, Some(tuple), noted).await.ok().map(Some);
                            (name, look, digest)
                        });
                        continue;
                    }
                    Some(State::Digest(digest)) => Some(digest),
                    None => None,
                };
                known.entry(look).or_default().insert(name, value);
            }
            if jobs.len() == 1 {
                let (name, look, value) = jobs.pop().expect("one content read").await;
                known.entry(look).or_default().insert(name, value);
            } else {
                for (name, look, value) in rt::all(jobs).await {
                    known.entry(look).or_default().insert(name, value);
                }
            }
        }
        known
    }

    /// History already identifies the only result that can stand. Read it once, including its launch key.
    /// A different launch needs no filesystem checks. No result can authorize reuse through an exclusion.
    pub(super) async fn check(
        &self,
        runtime: &rt::Context,
        store: &Store,
        checks: Vec<Check>,
        (verify, affected, seeded): (bool, bool, bool),
    ) -> Vec<(Decision, Verdict)> {
        let exclusion = |(reason, cause): Why, repeated: bool| {
            let mut decision = Decision::miss(reason, Some(reason), None);
            decision.cause = cause;
            if repeated && !seeded && !verify && !affected {
                decision.execution = Reason::Untraced;
            }
            decision
        };
        let keys = checks
            .iter()
            .filter_map(|check| match check.history {
                Ok(Key::Saved(key)) => Some((key, check.first, check.timeout)),
                _ => None,
            })
            .collect();
        let held = store.clone();
        let workspace = Arc::clone(&self.environment.workspace);
        // Validate records on their file workers. Keep only the observations that the launch can use.
        let scope = self.environment.team.as_ref().map(|(_, scope, _)| *scope);
        let read = move |(key, first, timeout)| {
            let signed = scope.map(|scope| store::key(&scope, &first));
            saved(&held, &workspace, key, first, signed, timeout)
        };
        let mut records = each_read((runtime, "records"), keys, read).await.into_iter();
        // Reject a changed launch before collecting any paths. Other records may still need the same paths.
        let mut misses = FastMap::<B3, Vec<usize>>::default();
        let mut saved: Vec<_> = checks
            .into_iter()
            .enumerate()
            .map(|(at, check)| {
                if let Key::Launch { first, why, repeated } = check.history? {
                    return Err(if first == check.first {
                        exclusion(why, repeated)
                    } else {
                        Decision::miss(Reason::Context, Some(why.0), None)
                    });
                }
                let (origin, observed, reason) = records.next().expect("one read per history key")?;
                if let Some((name, old)) = observed.env.first()
                    && name == ENVIRONMENT
                    && *old != Some(self.whole())
                {
                    if check.explain
                        && let Some(old) = *old
                    {
                        misses.entry(old).or_default().push(at);
                    }
                    return Err(Decision::miss(Reason::Environment, Some(reason), None));
                }
                match self.named_miss(&observed, reason) {
                    Some(miss) => Err(miss),
                    None => Ok((origin, observed, reason)),
                }
            })
            .collect();
        for (old, indices) in misses {
            if let Some(changes) = self.changes(runtime, store, old).await {
                for at in indices {
                    if let Err(miss) = &mut saved[at] {
                        miss.changes = Some(Arc::clone(&changes));
                    }
                }
            }
        }
        let paths = saved.iter().flatten().flat_map(|(_, observed, _)| &observed.paths);
        let known = self
            .observe((runtime, store), paths.map(|(name, look, _)| (name, *look)))
            .await;
        saved
            .into_iter()
            .map(|record| {
                let (origin, observed, reason) = match record {
                    Ok(record) => record,
                    Err(miss) if miss.execution == Reason::Untraced => return (miss, Verdict::Run),
                    Err(miss) => return (miss, Verdict::Trace),
                };
                for (name, look, old) in &observed.paths {
                    let value = known
                        .get(&sample(*look))
                        .and_then(|names| names.get(name))
                        .copied()
                        .flatten();
                    let why = match value {
                        Some(now) if now == *old => continue,
                        None => Reason::Observation,
                        Some(_) => match look {
                            Look::Entries | Look::Tree | Look::Metadata(crate::format::trace::Call::Listing) => {
                                Reason::Directory
                            }
                            Look::Content => Reason::File,
                            Look::Loader | Look::Search => Reason::Program,
                            _ => Reason::Metadata,
                        },
                    };
                    return (
                        Decision::miss(why, Some(reason), Some(name.to_string_lossy().into())),
                        Verdict::Trace,
                    );
                }
                if reason != Reason::Pass {
                    let decision = exclusion((reason, None), true);
                    let verdict = if decision.execution == Reason::Untraced {
                        Verdict::Run
                    } else {
                        Verdict::Trace
                    };
                    return (decision, verdict);
                }
                let (execution, action) = if verify {
                    (Reason::Verify, Verdict::Verify(origin, observed))
                } else if affected {
                    (Reason::Affected, Verdict::Trace)
                } else {
                    (Reason::Reused, Verdict::Reuse(origin, None))
                };
                let result = if execution == Reason::Reused {
                    Reason::Eligible
                } else {
                    Reason::Untraced
                };
                (
                    Decision {
                        launch: None,
                        recorded: Some(reason),
                        previous: Reason::Eligible,
                        execution,
                        result,
                        input: None,
                        cause: None,
                        changes: None,
                    },
                    action,
                )
            })
            .collect()
    }

    /// Validate the trace against a new sample before saving a pass or an exclusion.
    /// A failure still needs its full key to detect different outcomes for the same inputs.
    pub(super) async fn record(
        &self,
        (runtime, store, operation): (&rt::Context, &Store, &Arc<Operation>),
        (first, mut trace, verifying): (B3, trace::Trace, Option<B3>),
        (started, micros, passed, reason): (i64, u64, bool, Reason),
    ) -> Result<(B3, Observed), Why> {
        let mut observed = Observed {
            paths: Vec::with_capacity(trace.paths.len()),
            env: self.values(&mut trace),
        };
        let paths = std::mem::take(&mut trace.paths);
        let read = paths.iter().filter(|(_, look)| !matches!(look, Look::Metadata(_)));
        let known = self
            .observe((runtime, store), read.map(|(name, look)| (name, *look)))
            .await;
        let named = |reason, name: &OsStr| (reason, Some(format!("`{}`", name.to_string_lossy()).into()));
        for (name, look) in paths {
            let digest = match look {
                Look::Metadata(call) => trace.metadata(&name, call).map(Some),
                _ => known.get(&sample(look)).and_then(|names| *names.get(&name)?),
            };
            let digest = digest.ok_or_else(|| named(Reason::Observation, &name))?;
            observed.paths.push((name, look, digest));
        }
        if let Some(name) = trace.drifted(&observed.paths) {
            return Err(named(Reason::Drift, name));
        }
        // A path that changed at or after the start may hold another state than the case read. An entry that came and
        // went changed its directory. The time of a directory moves with each other entry, so a lookup keeps its own
        // stat. A lookup of a directory reads none of its entries, so only a change of its parent can replace it. A
        // search reads `PATH`. The reader of the trace compared each metadata reply with the state after the run, so
        // its path takes no time here: the directory of a path that is absent can gain an entry of another process.
        let timed = |look: &Look| !matches!(look, Look::Search | Look::Metadata(_));
        let mut names = observed.paths.iter().filter(|(_, look, _)| timed(look));
        let paths: Vec<(PathBuf, Look)> = (names.clone())
            .map(|(name, look, _)| (super::trace::path(&self.environment.root, name), *look))
            .collect();
        let late = move |(path, look): (PathBuf, Look)| {
            let mut stats = path.ancestors().map(|path| crate::sys::fs::metadata(path).ok());
            let late = |stat: Option<Metadata>| stat.is_some_and(|stat| stat.changed() >= started);
            let stat = stats.next().flatten();
            match look {
                Look::Kind if path.symlink_metadata().is_ok_and(|path| path.is_dir()) => {
                    late(stat) && late(stats.next().flatten())
                }
                Look::Kind => late(stat),
                _ => late(stat.or_else(|| stats.flatten().next())),
            }
        };
        let late = each_read((runtime, "observed inputs"), paths, late).await;
        if let Some((name, ..)) = late.iter().position(|late| *late).and_then(|at| names.nth(at)) {
            return Err(named(Reason::Recent, name));
        }
        let first = invocation(first, reason);
        let purity = match reason {
            Reason::Eligible if trace.asked.place || !self.environment.plain() => Purity::Tracked.in_workspace(),
            Reason::Eligible => Purity::Tracked,
            reason => Purity::Local(reason.id().to_owned()),
        };
        let key = purity.key(store::key(&first, &observed.digest()), &self.environment.workspace);
        let key = key.expect("no pass of a test is impure");
        // The lookup already validated and held this record. A matching fresh trace needs no second publication.
        if passed && verifying == Some(key) {
            return Ok((key, observed));
        }
        let (store, operation) = (store.clone(), Arc::clone(operation));
        if !passed {
            runtime.blocking(0, move || store.forget(&key)).await;
            return Ok((key, observed));
        }
        let note = if trace.asked.environ && !self.environment.noted.replace(true) {
            self.note()
        } else {
            None
        };
        let bytes = note.as_ref().map_or(0, |(_, bytes)| bytes.len());
        let team = self
            .environment
            .team
            .as_ref()
            .filter(|(team, _, _)| team.stage.is_some() && purity == Purity::Tracked)
            .and_then(|(team, scope, _)| {
                let cases = match self.cases {
                    None => None,
                    Some(cases) => Some(
                        cases
                            .iter()
                            .map(|(name, case)| match case {
                                Case::Passed | Case::Ignored => Some((name.clone(), *case == Case::Ignored)),
                                _ => None,
                            })
                            .collect::<Option<_>>()?,
                    ),
                };
                Some((Arc::clone(team), store::key(scope, &first), cases))
            });
        let write = move || {
            if let Some((team, signed, cases)) = team {
                team.stage_pass(signed, &observed, micros, cases)?;
            }
            if let Some((key, bytes)) = note {
                store.write_note(store::Notes::Environment, &key, &bytes);
            }
            let record = Recorded::without_output(&operation, observed, purity, micros);
            operation
                .record(&store, (&key, &first), record)
                .map(|(saved, _)| saved.observed)
        };
        let observed = (runtime.blocking(bytes, write).await)
            .map_err(|error| (Reason::Storage, Some(error.to_string().into())))?;
        Ok((key, observed))
    }
}

/// Each input that both traces `was` and `now` observed, with another value in each: each path in the order of `was`,
/// then each variable. An input that one trace alone observed is no difference of value: a fresh run that failed reads
/// what its failure reads, such as `RUST_BACKTRACE`. A path shows by its name, with `/` after a directory, and a
/// variable by its name.
pub(super) fn differences(was: &Observed, now: &Observed) -> Vec<String> {
    let paths: FastMap<(&OsStr, Look), Option<B3>> = (now.paths.iter())
        .map(|(name, look, digest)| ((name.as_os_str(), *look), *digest))
        .collect();
    let variables: FastMap<&str, Option<B3>> = (now.env.iter()).map(|(name, value)| (name.as_str(), *value)).collect();
    let changed = (was.paths.iter()).filter_map(|(name, look, digest)| {
        let now = paths.get(&(name.as_os_str(), *look))?;
        let name = name.to_string_lossy();
        (now != digest).then(|| match look {
            Look::Tree | Look::Entries => format!("`{name}/`"),
            Look::Search => format!("`{name}` on `PATH`"),
            _ => format!("`{name}`"),
        })
    });
    let set = (was.env.iter()).filter_map(|(name, value)| {
        let now = variables.get(name.as_str())?;
        (now != value).then(|| match name.as_str() {
            ENVIRONMENT => "the environment".to_owned(),
            name => format!("the variable `{name}`"),
        })
    });
    let mut shown: Vec<String> = Vec::new();
    for text in changed.chain(set) {
        if !shown.contains(&text) {
            shown.push(text);
        }
    }
    shown
}

/// What reads the state of the paths of the cases of a run unit on a file worker: the root that names each path, and
/// the `PATH` of a search.
#[derive(Clone)]
struct Reader {
    root: PathBuf,
    dirs: OsString,
}

/// The loader and a content read ask for the same bytes. The recorded observations keep their own kinds.
fn sample(look: Look) -> Look {
    if look == Look::Loader { Look::Content } else { look }
}

/// What a file worker reads of one observed path: its digest now, or the file whose content the root digests
/// ([`Inputs::observe`]). A digest of `None` is a path with nothing there.
enum State {
    Digest(Option<B3>),
    File(PathBuf, Tuple),
}

impl Reader {
    /// The state now of the path `name`, which a case observed as `look`: the file of a content, the entries of a
    /// directory with their kinds, the kind of a path, its kind, mode, and change time for `Rights`, or the files that
    /// a search of `PATH` meets. A path that the host does not let subrosa reach has the kind `DENIED`.
    fn state(&self, name: &OsStr, look: Look) -> io::Result<State> {
        use crate::sys::fs;

        if look == Look::Search {
            let mut found = Vec::new();
            for dir in std::env::split_paths(&self.dirs).filter(|dir| dir.is_absolute()) {
                let file = dir.join(name);
                if fs::metadata(&file).is_ok_and(|metadata| metadata.kind == EntryKind::File)
                    && super::action::meets(
                        &mut found,
                        &file,
                        fs::observed(&file, crate::format::trace::Call::Executable),
                    )
                {
                    break;
                }
            }
            return Ok(State::Digest((!found.is_empty()).then(|| B3::of(&found))));
        }
        let path = super::trace::path(&self.root, name);
        if let Look::Metadata(call) = look {
            return Ok(State::Digest(fs::observed(&path, call)));
        }
        let kind = |metadata: &Metadata| B3::of(&kind_value(metadata.kind).to_le_bytes());
        let found = match fs::metadata(&path) {
            Ok(metadata) => Some(metadata),
            Err(error) if absent(&error) => None,
            // The queries of the kind and of the rights give these digests of a path that the host does not let
            // subrosa reach.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && matches!(look, Look::Kind) => {
                return Ok(State::Digest(Some(B3::of(&DENIED.to_le_bytes()))));
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && matches!(look, Look::Rights) => {
                return Ok(State::Digest(Some(rights(None))));
            }
            Err(error) => return Err(error),
        };
        Ok(match (look, found) {
            (Look::Content | Look::Loader, Some(metadata)) if metadata.kind == EntryKind::File => {
                State::File(path, metadata.tuple)
            }
            (Look::Entries, Some(metadata)) if metadata.kind == EntryKind::Dir => State::Digest(Some(entries(&path)?)),
            (Look::Kind, Some(metadata)) => State::Digest(Some(kind(&metadata))),
            (Look::Rights, Some(metadata)) => State::Digest(Some(rights(Some(&metadata)))),
            _ => State::Digest(None),
        })
    }
}

/// The most records that one job of [`each_read`] reads.
const READS: usize = 64;

/// What `read` gives of each item of `items`, in order. The root reads a few while its turn lasts, and the file
/// workers read the rest at once, in jobs of at most [`READS`] items ([`rt::Context::start_batch`]). `name` names
/// the jobs in a trace.
async fn each_read<I: Send + 'static, T: Send + 'static>(
    (runtime, name): (&rt::Context, &'static str),
    items: Vec<I>,
    read: impl Fn(I) -> T + Clone + Send + 'static,
) -> Vec<T> {
    let mut values = Vec::with_capacity(items.len());
    let mut items = items.into_iter();
    while !items.as_slice().is_empty() {
        let batch = runtime.start_batch(name, READS, &mut items, read.clone()).await;
        values.extend(batch.finish().await);
    }
    values
}

/// The digest of the entries of the directory `dir`: each name with the kind of its entry, sorted by name, as the query
/// of the entries of a directory gives them (`action::observed_digest`).
fn entries(dir: &Path) -> io::Result<B3> {
    let mut entries: Vec<(Vec<u8>, EntryKind)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = crate::sys::fs::kind(entry.file_type()?);
        entries.push((native::bytes(&entry.file_name()).into_owned(), kind));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(listing(entries))
}

/// The digest of the entries `entries` of a directory, each a name with its kind, in the order of their names.
pub(super) fn listing<N: AsRef<[u8]>>(entries: impl IntoIterator<Item = (N, EntryKind)>) -> B3 {
    let mut e = Encoder::new(Domain::Fingerprint);
    for (name, kind) in entries {
        e.bytes(name.as_ref());
        e.u8(kind as u8);
    }
    e.finish()
}

/// Whether `error` says that nothing is at a path.
fn absent(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

impl Exec<'_> {
    /// All test pass keys use the identity of their working root, including its earlier cached passes.
    fn test_workspace(&self) -> Arc<str> {
        let id = if self.root == self.project.dir.as_ref() {
            &self.workspace
        } else {
            self.test_workspace.get_or_init(|| store::workspace(&self.root).into())
        };
        Arc::clone(id)
    }

    /// The tracer of the cases of a run unit, which the build took before its first action, with the operation whose
    /// directory holds their records. `None` when the build has no tracer. With no operation, a case runs with no
    /// trace, and the next command that writes the store reports why it cannot.
    pub(super) async fn traced_cases(&mut self, cx: &mut Cx<'_>) -> Option<Traced> {
        let trace::Tracing::Ready(Some(tracer)) = &self.tracer else {
            return None;
        };
        let tracer = Arc::clone(tracer);
        let operation = self.begun(cx).await.ok()?;
        Some(Traced {
            tracer,
            operation,
            root: self.root.clone(),
            top: self.checkout(cx).await,
            doctest: false,
            forced: None,
        })
    }
}
