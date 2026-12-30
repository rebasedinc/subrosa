//! The nodes of `sr doc` in the schedule: each step, then the key and the seal of the group and the decision of the doc
//! directory. The shared steps document the crates of the store into the output directory of the group, which is one
//! result of the store. The decision places the tree of the group in the doc directory, or keeps the pages there.
//! Each local step writes its pages in dependency order. A first build with several local writers can
//! prepare a private tree before all compiler inputs arrive. The last step publishes the tree and its state.

use std::{
    ffi::OsString,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

use super::{
    Done, Feed, Outcome, Report,
    action::{Access, Exec, Failed, InvocationClaim, Keyed, Miss, Publication, Ran, Reused, Stage},
    report,
    schedule::{Emitted, Unpublished},
    store_error,
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder, unhex},
    engine::{
        Cx,
        inputs::{Drift, Written},
    },
    format::{
        events::{End, Why},
        rustc::{Message, Reported},
    },
    model::{
        Id, Interner,
        hash::{FastMap, FastSet},
    },
    plan::{Artifact, Need, Unit, Units},
    store::{self, Observed, Purity},
    sys::{fs, process::Status, rt},
    toolchain::{Lowering, lower::crate_name},
};

/// Keeps the human progress line current through completion, failure, and cancellation.
struct Publishing(Arc<Feed>);

impl Publishing {
    fn start(cx: &mut Cx<'_>) -> Option<Self> {
        let feed = cx.lent::<Report>()?.feed.clone()?;
        feed.publishing_docs.fetch_add(1, Ordering::Relaxed);
        Some(Self(feed))
    }
}

impl Drop for Publishing {
    fn drop(&mut self) {
        self.0.publishing_docs.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The doc state, below the doc directory.
const STATE: &str = ".subrosa/state";
/// The first line of the doc state.
const HEADER: &str = "subrosa-doc 1";
/// Rustdoc writes one index record for each crate here.
pub(super) const PARTS: &str = ".subrosa/parts";

/// The same metadata arguments enter the invocation key, its description, and the native rustdoc command.
pub(super) fn arguments(lowering: &Lowering, index: usize, enabled: bool, sink: &mut impl crate::toolchain::Sink) {
    let Some(step) = index
        .checked_sub(lowering.len())
        .and_then(|at| lowering.steps.get(at))
        .filter(|_| enabled)
    else {
        return;
    };
    use crate::toolchain::{Arg, Symbol};
    sink.arg(Arg::Text("-Zunstable-options"));
    sink.arg(Arg::Text("--write-doc-meta-dir"));
    sink.arg(Arg::At {
        before: "",
        at: if step.shared { Symbol::Out } else { Symbol::Doc },
        after: &format!("/{PARTS}"),
    });
}

/// The doc state: the key of the group, and the key and the layer of each local crate that the doc directory holds, in
/// the order of their names. The key of the group is whole, so the store finds its tree. A key of a crate is its first
/// 32 hex digits, which name its record in the store. A crate whose step has no record has no key. It stays in the
/// state, so the decision knows each crate of the doc directory. It reads as changed: a request that documents it runs
/// it again, and a request that does not document it removes its pages.
#[derive(Debug, Default, PartialEq, Eq)]
struct State {
    group: Option<B3>,
    /// Each crate: its name, the digits of its key, and whether it is of the hot layer.
    crates: Vec<(String, Option<String>, bool)>,
}

impl State {
    /// The state that `text` holds, or `None` when it holds none: another first line, a line that does not parse, or
    /// crates out of the order of their names. Each line ends with a line feed.
    fn parse(text: &str) -> Option<Self> {
        let key = |text: &str| text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
        let mut lines = text.strip_suffix('\n')?.split('\n');
        let group = match (lines.next()?, lines.next()?) {
            (HEADER, "-") => None,
            (HEADER, group) => Some(B3::from_bytes(unhex(group)?)),
            _ => return None,
        };
        let mut crates: Vec<(String, Option<String>, bool)> = Vec::new();
        for line in lines {
            let mut parts = line.split(' ');
            let (Some(name), Some(digits), Some(layer @ ("cold" | "hot")), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return None;
            };
            if !crate::project::is_crate_name(name, false)
                || !(key(digits) || digits == "-")
                || crates.last().is_some_and(|(last, ..)| last.as_str() >= name)
            {
                return None;
            }
            let digits = (digits != "-").then(|| digits.to_owned());
            crates.push((name.to_owned(), digits, layer == "hot"));
        }
        Some(Self { group, crates })
    }

    fn text(&self) -> String {
        let group = self
            .group
            .map_or_else(|| "-".to_owned(), |key| key.hex().digits(64).to_owned());
        let mut text = format!("{HEADER}\n{group}\n");
        for (name, key, hot) in &self.crates {
            let key = key.as_deref().unwrap_or("-");
            writeln!(text, "{name} {key} {}", if *hot { "hot" } else { "cold" }).unwrap_or_default();
        }
        text
    }

    /// The key that the state holds for the crate `name`, and whether the crate is of the hot layer.
    fn key(&self, name: &str) -> Option<(Option<&str>, bool)> {
        let at = (self.crates.binary_search_by(|(known, ..)| known.as_str().cmp(name))).ok()?;
        Some((self.crates[at].1.as_deref(), self.crates[at].2))
    }
}

/// What keying a step gives ([`Exec::lookup`]): an earlier result of its key, or the path sets that it checked.
type Lookup = Result<Reused, Keyed>;

/// The first 32 hex digits of `key`, as the doc state holds the key of a crate.
fn digits(key: &B3) -> String {
    key.hex().digits(32).to_owned()
}

/// A node of a doc request in the schedule. The nodes follow the actions. Each step comes in plan order
/// (`Lowering::steps`), then the key and the seal of the group, then the decision of the doc directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Node {
    /// The step at this place of the steps.
    Step(usize),
    /// The group claim and the decision to reuse or start its private tree.
    Key,
    /// The records of the group, once each shared step ran.
    Seal,
    Decision,
}

impl Node {
    /// The node at place `at` after the actions of a doc request of `steps` steps.
    pub(super) fn at(at: usize, steps: usize) -> Self {
        match at.checked_sub(steps) {
            None => Self::Step(at),
            Some(0) => Self::Key,
            Some(1) => Self::Seal,
            Some(_) => Self::Decision,
        }
    }
}

/// The number of nodes of a doc request of `steps` steps. Each step is a node, and so are the key and the seal of the
/// group and the decision.
pub(super) const fn nodes(steps: usize) -> usize {
    match steps {
        0 => 0,
        _ => steps + 3,
    }
}

/// A sibling of the public directory. A successful rename publishes every writer together.
struct Prepared(PathBuf);

impl Drop for Prepared {
    fn drop(&mut self) {
        // A failed build can leave only private pages. Cleanup cannot change its result.
        remove(&self.0).unwrap_or_default();
    }
}

/// A doc request while its build runs. It holds the claim of the doc directory and the
/// state that the build read under it. It also holds the group of the shared steps, the decision, and what each step
/// gave.
pub(super) struct Docs {
    /// The claim of the doc directory, which the build holds from before its first action to the end of its state.
    claim: Option<fs::Lock>,
    prepared: Option<Prepared>,
    state: Option<State>,
    /// The copy of the shared entries after the cold layer, relative to the doc directory.
    base: &'static str,
    /// The previous invocation of each documentation unit and any reason it could not be reused.
    previous: FastMap<B3, (B3, Option<String>)>,
    /// Whether each step can run: each step of the request, and each local crate of the state, which a rebuild runs.
    runs: Vec<bool>,
    /// The place of each shared step of the request, in plan order.
    shared: Vec<usize>,
    /// The claim for builds that document the same shared units.
    group_claim: B3,
    /// The exclusive claim of a group that starts before its compiled inputs are ready.
    cold_claim: Option<fs::Lock>,
    /// The invocation digest of each shared step, once its compiled inputs are ready.
    invocations: Vec<B3>,
    group: Group,
    /// What the run of each shared step gave, with its place, in the order of the ends.
    ran: Vec<(usize, Run)>,
    /// What keying gave each local step: in the decision, or before a run on a hit, by its place.
    keyed: Vec<Option<Lookup>>,
    /// What the decision does with the doc directory, once it decided.
    mode: Option<Mode>,
    /// Whether the crate of each local step is of the hot layer after this build, by its place.
    hot: Vec<bool>,
    /// The cold steps of a rebuild that did not give their run yet. The last one copies the base.
    cold: usize,
    /// Whether the hot steps of a rebuild can start: the base is copied, or a cold step failed, so no base comes.
    released: bool,
    /// The crate directories of the doc directory in a rebuild: those of the tree of the group, and that of each local
    /// crate that runs. The base takes each other entry but `.subrosa` and `src`.
    crates: Vec<String>,
    /// The group that the new doc state names.
    named: Option<B3>,
    /// The index record of each changed crate before rustdoc replaces it, with its digest ([`record_digest`]). A new or
    /// removed crate needs a full merge.
    previous_parts: Option<Vec<(PathBuf, B3)>>,
    /// The key that the doc state takes for each local step that ran, or `None` when the store keeps no record of it.
    keys: Vec<Option<Option<B3>>>,
    /// The result of each step that has one: the group at its first shared step, and each local crate.
    results: Vec<Option<Done>>,
    /// Whether the doc request ended: the decision kept the pages, or the state is written.
    ended: bool,
}

/// What the decision does with the doc directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// It keeps the pages, and no local step runs.
    Nothing,
    /// The shared entries take the base again, and each hot crate runs.
    Restore,
    /// The doc directory takes the tree of the group. The cold crates run, then the base is copied, then the hot crates
    /// run.
    Rebuild,
}

/// Where the group of the shared steps is.
enum Group {
    /// Its key has no result yet.
    Unkeyed,
    /// Its key has no record. Each shared step runs into its directory, and the seal records the runs.
    Miss(Box<Miss>, Option<Why>),
    /// Each shared step ran, and the publication of the seal runs beside the lane: the output directory of the group,
    /// and whether each run held its inputs.
    Sealing(String, bool),
    /// Its tree is sealed in the store: the record of its key has it, or the seal recorded the runs. Its result is at
    /// its first shared step. With its key when the store has its record.
    Sealed(Option<B3>),
}

impl Docs {
    /// Compares a local invocation or a shared group with the previous result of its unit.
    fn why(&self, unit: B3, invocation: B3) -> Option<Why> {
        let (before, impure) = self.previous.get(&unit)?;
        if *before == invocation {
            impure.clone().map(Why::Impure)
        } else {
            Some(Why::Inputs)
        }
    }

    /// Lets the claim of the key of a group that failed go, with its unit of claim capacity.
    /// So another `sr doc` that waits for the claim goes on, and so does each action of this build that waits for a
    /// unit of claim capacity.
    pub(super) fn failed(&mut self) {
        self.cold_claim = None;
        if let Group::Miss(miss, _) = &mut self.group {
            miss.claim = None;
        }
    }

    pub(super) fn shared(&self) -> &[usize] {
        &self.shared
    }

    /// The result of each step that has one.
    pub(super) fn results(&self) -> &[Option<Done>] {
        &self.results
    }

    /// The result of each step, when the doc request ended ([`finish`]).
    pub(super) fn ended(self) -> Option<Vec<Option<Done>>> {
        self.ended.then_some(self.results)
    }

    /// Whether the hot steps of a rebuild can start. They can start once the last cold step
    /// copied the base, or once each cold step ended, as `ended` gives it by its place. A cold step that failed or that a
    /// stop skipped gives no base. The rebuild then fails, so the hot steps can run with no base.
    pub(super) fn released(&mut self, ended: impl Fn(usize) -> bool) -> bool {
        let cold = |at: usize| self.runs[at] && !self.shared.contains(&at) && !self.hot[at];
        self.released |= (0..self.runs.len()).filter(|&at| cold(at)).all(&ended);
        self.released
    }
}

/// Takes the claim of the doc directory of `exec`, then reads its state as an input of the build. One build at a time
/// writes the doc directory. A build that waits for the claim gives SR5065 at once, and holds no token while it waits.
/// It then reads the state that the other build wrote, and builds the actions that this state needs. An interrupt stops
/// the wait.
async fn claimed(cx: &mut Cx<'_>, exec: &Exec<'_>) -> Result<(fs::Lock, Option<State>, Option<Prepared>), Failed> {
    let dir = exec.doc_dir();
    let (store, path, notices) = (exec.store.clone(), dir.clone(), cx.runtime().notices());
    let open = move || {
        let mut claim = store.path_claim("doc-dir", &path)?;
        match claim.take(fs::try_lock) {
            Ok(()) => Ok(rt::Acquisition::Ready(claim.into_lock())),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                notices.write(&busy(&path));
                Ok(rt::Acquisition::Wait(move |cancel: &std::sync::atomic::AtomicBool| {
                    claim.take(|file| fs::waited(file, cancel, fs::wait_lock))?;
                    Ok(claim.into_lock())
                }))
            }
            Err(error) => Err(error),
        }
    };
    let claims = rt::Claims::new(1);
    let claim = (claims.work(cx.runtime(), open, std::future::pending()))
        .expect("one claim of the doc directory has one native wait")
        .await
        .map_err(|error| vec![store_error(&error)])?
        .into_inner();
    let path = dir.join(STATE);
    cx.get::<Written>(&path).await?;
    // A shared group publishes its own records even if a local compiler fails. Keep that decision separate.
    let mut requested = exec.lowering.steps.iter().filter(|step| step.requested);
    let parallel = requested.clone().nth(1).is_some() && !requested.any(|step| step.shared);
    let (state, prepared) = cx
        .runtime()
        .blocking(0, move || {
            let state = std::fs::read_to_string(&path).ok().as_deref().and_then(State::parse);
            let mut prepared = None;
            if parallel && state.is_none() && !dir.try_exists()? {
                let private = fs::unique(&dir);
                std::fs::create_dir_all(private.parent().expect("doc has a parent"))?;
                std::fs::create_dir(&private)?;
                prepared = Some(Prepared(private));
            }
            Ok::<_, std::io::Error>((state, prepared))
        })
        .await
        .map_err(|error| vec![doc_error(&exec.doc_dir(), &error)])?;
    Ok((claim, state, prepared))
}

/// Takes the claim of the doc directory of `exec` and its state ([`claimed`]), and keeps them for the build. Then gives
/// whether each node runs. An action runs when a step that can run needs it, also through
/// another action. A step can run when the request documents its crate, or when the state holds its crate with a key,
/// which a rebuild runs too. A crate of the state with no key runs only when the request documents it, so no request
/// fails on a crate that it does not name. The key and the seal run when the request has a shared step, and the
/// decision runs.
pub(super) async fn wanted(
    cx: &mut Cx<'_>,
    exec: &mut Exec<'_>,
    previous: Option<&Outcome>,
) -> Result<Vec<bool>, Failed> {
    let (claim, state, prepared) = claimed(cx, exec).await?;
    let steps = &exec.lowering.steps;
    let held = |at: usize| {
        (state.as_ref()).is_some_and(|state| state.key(&exec.documents(at)).is_some_and(|(key, _)| key.is_some()))
    };
    let runs: Vec<bool> = (0..steps.len())
        .map(|at| steps[at].requested || (!steps[at].shared && held(at)))
        .collect();
    let shared: Vec<usize> = (0..steps.len())
        .filter(|&at| steps[at].shared && steps[at].requested)
        .collect();
    // A single writer can publish the whole tree. A separate merge loses the crate name in help and settings.
    // Keep its base distinct so a warm build cannot reuse pages from the old merger.
    let base = if shared.is_empty()
        && state.as_ref().is_none_or(|state| state.group.is_none())
        && runs.iter().filter(|&&run| run).count() == 1
    {
        exec.doc_parts = false;
        exec.native_doc_index = false;
        ".subrosa/single"
    } else {
        ".subrosa/base"
    };
    // A no-deps request keeps the group of the state. A build with no metadata flags of rustdoc can have published that
    // group with only the shared index of rustdoc. Then rustdoc updates that index.
    if exec.doc_parts
        && shared.is_empty()
        && steps.iter().any(|step| step.shared)
        && let Some(key) = state.as_ref().and_then(|state| state.group)
    {
        let store = exec.store.clone();
        exec.doc_parts = cx
            .runtime()
            .blocking(0, move || {
                store
                    .result(&key)
                    .is_none_or(|record| store.path(&record.dir).join(PARTS).is_dir())
            })
            .await;
    }
    let starts: Vec<usize> = (0..steps.len())
        .filter(|&at| runs[at])
        .flat_map(|at| exec.dependencies.get(steps[at].unit.index()))
        .map(|need| need.action as usize)
        .collect();
    let mut wanted = exec.dependencies.wanted(starts);
    wanted.extend(&runs);
    wanted.extend([!shared.is_empty(), !shared.is_empty(), true]);
    let count = steps.len();
    let previous = previous
        .into_iter()
        .flat_map(|outcome| outcome.docs.iter().flatten())
        .map(|done| (done.unit, (done.invocation, done.impure.clone())))
        .collect();
    let mut claim_key = Encoder::new(Domain::Docs);
    claim_key.str("shared documentation claim");
    for &at in &shared {
        claim_key.digest(&exec.units.units[steps[at].unit.index()].id);
    }
    let group_claim = claim_key.finish();
    let cold_claim = if let Some(&head) = shared.first()
        && state.as_ref().is_none_or(|state| state.group.is_none())
    {
        let store = exec.store.clone();
        let count = shared.len();
        let first = format!(
            "{} {} ",
            exec.documents(head),
            exec.lowering.version(steps[head].unit.index())
        );
        cx.runtime()
            .blocking(0, move || -> std::io::Result<_> {
                let mut claim = store.open_claim(&group_claim)?;
                match claim.take(fs::try_lock) {
                    // A failed prefix check leaves the exact lookup authoritative.
                    Ok(()) if !store.may_document(count, &first).unwrap_or(true) => Ok(Some(claim.into_lock())),
                    Ok(()) => Ok(None),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                    Err(error) => Err(error),
                }
            })
            .await
            .map_err(|error| vec![store_error(&error)])?
    } else {
        None
    };
    exec.docs = Some(Docs {
        claim: Some(claim),
        prepared,
        base,
        state,
        previous,
        runs,
        shared,
        group_claim,
        cold_claim,
        invocations: Vec::new(),
        group: Group::Unkeyed,
        ran: Vec::new(),
        keyed: (0..count).map(|_| None).collect(),
        mode: None,
        hot: vec![false; count],
        cold: 0,
        released: false,
        crates: Vec::new(),
        named: None,
        previous_parts: None,
        keys: vec![None; count],
        results: vec![None; count],
        ended: false,
    });
    Ok(wanted)
}

/// Each step needs its own compiled inputs and any earlier step that writes the same name.
/// A shared step also needs the group claim. A possible cache hit needs all compiled inputs for the exact lookup.
/// The seal and the decision need every shared step and the key, not each other. The seal waits for the end of the
/// decision on the lane, then publishes beside the lane. So the local steps run beside the seal. Local steps need the
/// decision that places the complete group in the documentation directory.
pub(super) fn needs(exec: &Exec<'_>, node: Node) -> Vec<Need> {
    let (steps, first) = (&exec.lowering.steps, exec.lowering.len());
    let docs = exec.docs();
    let end = |index: usize| Need {
        action: u32::try_from(index).unwrap_or(u32::MAX),
        artifact: Artifact::Run,
    };
    let check = |at: usize| {
        (exec.dependencies.get(steps[at].unit.index()).iter().copied()).map(|need| Need {
            artifact: match need.artifact {
                Artifact::Metadata => Artifact::Library,
                artifact => artifact,
            },
            ..need
        })
    };
    let mut needs: Vec<Need> = match node {
        Node::Step(at) => {
            let after = (steps[at].after.iter())
                .map(|&early| early as usize)
                .filter(|&early| docs.runs[early])
                .map(|early| end(first + early));
            let group = end(exec.node(if steps[at].shared { Node::Key } else { Node::Decision }));
            check(at).chain(after).chain([group]).collect()
        }
        Node::Key if docs.cold_claim.is_some() => Vec::new(),
        Node::Key => docs.shared.iter().flat_map(|&at| check(at)).collect(),
        Node::Seal => (docs.shared.iter().map(|&at| end(first + at)))
            .chain([end(exec.node(Node::Key))])
            .collect(),
        // A private tree has no pages to validate. Each writer keys its inputs when ready.
        Node::Decision if docs.prepared.is_some() => Vec::new(),
        Node::Decision => {
            let key = (!docs.shared.is_empty()).then(|| end(exec.node(Node::Key)));
            let group = (docs.shared.iter().map(|&at| end(first + at))).chain(key);
            let local = (0..steps.len())
                .filter(|&at| !steps[at].shared && (steps[at].requested || exec.doc_parts && docs.runs[at]));
            group.chain(local.flat_map(check)).collect()
        }
    };
    needs.sort_unstable_by_key(|need| need.action);
    needs.dedup_by_key(|need| need.action);
    needs
}

/// What the lane takes up for a doc node.
pub(super) enum Work {
    /// The node is ready: each of its needs ended.
    Ready(Node),
    /// The key holds the claim of the shared units.
    Claimed(InvocationClaim),
    /// The process of the step ended after this many microseconds, and rustdoc wrote these messages.
    Ended(Box<Miss>, Box<Ran>, Vec<Message>, u64),
    /// The publication of the seal ended with this stage, with the invocation and observed digests of the group.
    Sealed(Box<(B3, B3, std::io::Result<Stage>)>),
}

/// What a doc node does next, which the schedule carries out.
pub(super) enum Next {
    /// It ends. Its output directory goes once no other node holds it, unless a publication took the directory.
    End(End),
    /// It starts again, because its run lacked a variable of the shell ([`Exec::lacks`]).
    Again,
    /// Its process runs in the output directory of `miss`, which it holds while it runs when `holds`.
    Run {
        miss: Box<Miss>,
        holds: bool,
        why: Option<Why>,
    },
    /// The key takes the claim of the shared units.
    Claim(B3),
    /// The key has no record. It ends, and the seal holds the new output directory of the group until its records, or
    /// until the group fails.
    Miss(String),
    /// A hot step of a rebuild waits for the base of the doc directory ([`Docs::released`]). It holds no token and no
    /// claim while it waits.
    Hold,
    /// The seal publishes the group beside the lane, with the invocation and observed digests of the group. So no
    /// local step waits for the seal to start.
    Seal(Box<Publication>, B3, B3),
    Failed(Failed),
}

/// Takes up the doc node `index` of `exec` on the lane, for `work`. A step that publishes takes its output directory
/// from `unpublished`.
pub(super) async fn step(
    exec: &mut Exec<'_>,
    cx: &mut Cx<'_>,
    unpublished: &mut Unpublished,
    index: usize,
    work: Work,
) -> Next {
    let next = match work {
        Work::Ready(Node::Step(at)) if exec.lowering.steps[at].shared => shared(exec, cx, at).await,
        Work::Ready(Node::Step(at)) => local(exec, cx, at).await,
        Work::Ready(Node::Key) if exec.docs().cold_claim.is_some() => {
            let key = exec.docs().group_claim;
            let keyed = Keyed {
                invocation: key,
                prediction: key,
                sets: Vec::new(),
                checked: Vec::new(),
            };
            new_group(exec, cx, keyed, None, None).await
        }
        Work::Ready(Node::Key) => Ok(Next::Claim(exec.docs().group_claim)),
        Work::Claimed(claim) => keyed(exec, cx, claim).await,
        Work::Ready(Node::Seal) => seal(exec),
        Work::Ready(Node::Decision) => decide(exec, cx).await,
        Work::Ended(miss, ran, messages, duration) => {
            let at = index - exec.lowering.len();
            ended(exec, cx, unpublished, at, (miss, ran), (messages, duration)).await
        }
        Work::Sealed(sealing) => {
            let (invocation, observed, stage) = *sealing;
            sealed(exec, cx, (invocation, observed), stage).await
        }
    };
    next.unwrap_or_else(Next::Failed)
}

/// The shared step at `at`, which is ready after the key of its group. After a hit of the
/// key, it ends with no run. After a miss, it runs into the directory of the group.
async fn shared(exec: &mut Exec<'_>, cx: &mut Cx<'_>, at: usize) -> Result<Next, Failed> {
    let (dir, sets, why) = match &exec.docs().group {
        Group::Miss(miss, why) => (miss.dir.clone(), miss.sets.first().cloned(), why.clone()),
        Group::Sealed(_) => return Ok(no_run()),
        // A shared step needs the key, which keys the group.
        Group::Unkeyed | Group::Sealing(..) => return Err(out_of_order("a shared step out of its group")),
    };
    let index = exec.lowering.len() + at;
    let invocation = exec.invocation(index);
    let declared = exec.declared(cx, index, sets.iter().flat_map(|set| &set.env));
    let miss = exec.run_in(cx, dir, invocation, declared).await?;
    Ok(Next::Run { miss, holds: true, why })
}

/// The local step at `at`, which is ready after the decision. When the decision keeps
/// its pages, it ends with no run. A restore runs each hot crate, and a rebuild runs each crate. A hot step of a rebuild
/// waits until the base is copied. On a hit of its key, it runs in the output directory of the record and writes no
/// record. Else it runs in a new output directory.
async fn local(exec: &mut Exec<'_>, cx: &mut Cx<'_>, at: usize) -> Result<Next, Failed> {
    let index = exec.lowering.len() + at;
    let docs = exec.docs_mut();
    let runs = match docs.mode {
        Some(Mode::Rebuild) => true,
        Some(Mode::Restore) => docs.hot[at],
        Some(Mode::Nothing) | None => false,
    };
    if docs.mode == Some(Mode::Rebuild) && docs.hot[at] && !docs.released {
        return Ok(Next::Hold);
    }
    let keyed = docs.keyed[at].take();
    if !runs {
        docs.results[at] = keyed.and_then(Result::ok).map(|reused| reused.done);
        exec.flush_diagnostics(cx, index);
        return Ok(no_run());
    }
    let keyed = match keyed {
        Some(keyed) => keyed,
        None => exec.lookup(cx, (index, exec.invocation(index)), Access::Build).await?,
    };
    match keyed {
        Ok(reused) => {
            // The directory is reusable, but rustdoc will report the diagnostics of this render.
            exec.deferred.borrow_mut().remove(&index);
            let (store, workspace) = (exec.store.clone(), exec.workspace.clone());
            let (dir, run) = (reused.done.dir.clone(), (reused.done.invocation, reused.done.observed));
            let recorded = move || super::recorded(&store, run, &workspace);
            let recorded = cx.runtime().blocking(0, recorded).await;
            let names = recorded.iter().flat_map(|recorded| &recorded.observed.env);
            let declared = exec.declared(cx, index, names.map(|(name, _)| name));
            let miss = exec.run_in(cx, dir, run.0, declared).await?;
            exec.docs_mut().keyed[at] = Some(Ok(reused));
            Ok(Next::Run {
                miss,
                holds: false,
                why: None,
            })
        }
        Err(keyed) => {
            let why = exec.docs().why(exec.identity(index).0, keyed.invocation);
            let lines = exec.text(index);
            let consumed = exec.consumed(index).into_iter().map(|(_, digest)| digest).collect();
            let declared = exec.declared(cx, index, keyed.sets.iter().take(1).flat_map(|set| &set.env));
            let miss = exec.miss(cx, keyed, (lines, consumed, declared)).await?;
            Ok(Next::Run { miss, holds: true, why })
        }
    }
}

/// The end of a doc node that has nothing to run: the key of its group has a record, or the decision keeps the pages.
const fn no_run() -> Next {
    Next::End(End::Reused)
}

/// Keeps the invocation digest of each shared step of `exec` for the key of the group, and gives the invocation digest
/// of the group.
fn invocation(exec: &mut Exec<'_>) -> B3 {
    let first = exec.lowering.len();
    let invocations: Vec<B3> = (exec.docs().shared.iter())
        .map(|&at| exec.invocation(first + at))
        .collect();
    let invocation = group(&invocations);
    exec.docs_mut().invocations = invocations;
    invocation
}

/// Keys a shared group by its observation rules, search index version, and ordered step invocations.
fn group(invocations: &[B3]) -> B3 {
    let mut e = Encoder::new(Domain::Docs);
    e.str("path and observation kind");
    e.u32(crate::format::rustdoc::VERSION);
    e.u64(u64::try_from(invocations.len()).unwrap_or(u64::MAX));
    for invocation in invocations {
        e.digest(invocation);
    }
    e.finish()
}

/// The line of a shared step in the invocation record of its group: its crate, its
/// version, and its invocation digest. [`crate_of`] reads it.
fn group_line(krate: &str, version: &str, invocation: &B3) -> String {
    format!("{krate} {version} {}", invocation.hex().digits(64))
}

/// The crate of a [`group_line`] of the invocation record of a group.
fn crate_of(line: &str) -> &str {
    line.split(' ').next().unwrap_or_default()
}

/// Looks up the exact group invocation under the claim for its shared units.
/// It keys as an action does. A hit gives the result of the group at its first shared step. A miss takes a
/// new output directory. Its invocation record takes the crate, the version, and the invocation digest of each step.
/// The miss holds the claim until the records of the group, or until the group fails.
async fn keyed(exec: &mut Exec<'_>, cx: &mut Cx<'_>, claim: InvocationClaim) -> Result<Next, Failed> {
    let first = exec.lowering.len();
    let invocation = invocation(exec);
    let shared = exec.docs().shared.clone();
    // The steps of the group are of trees of the store, so no variable of theirs names the worktree. So the first step
    // gives the value of each variable that the group observed.
    let head = first + shared[0];
    let found = exec.lookup(cx, (head, invocation), Access::Build).await?;
    let keyed = match found {
        Ok(reused) => {
            let docs = exec.docs_mut();
            docs.results[shared[0]] = Some(reused.done);
            docs.group = Group::Sealed(Some(reused.key));
            return Ok(no_run());
        }
        Err(keyed) => keyed,
    };
    let why = exec.docs().why(exec.identity(head).0, invocation);
    new_group(exec, cx, keyed, Some(claim), why).await
}

/// Starts the private tree that the shared steps fill before publication.
async fn new_group(
    exec: &mut Exec<'_>,
    cx: &mut Cx<'_>,
    keyed: Keyed,
    claim: Option<InvocationClaim>,
    why: Option<Why>,
) -> Result<Next, Failed> {
    let mut miss = exec.miss(cx, keyed, Default::default()).await?;
    miss.claim = claim;
    let dir = miss.dir.clone();
    exec.docs_mut().group = Group::Miss(miss, why);
    Ok(Next::Miss(dir))
}

/// The step at `at`, whose process ended. It starts again when it lacked a variable of the shell. The next run can have
/// other items, so the pages of its crate go first. A shared step gives its run to the group. The last shared step then removes
/// `help.html` and `settings.html` from the tree of the group, which name the crate that ran last. The last
/// cold step of a rebuild copies the base first. So a copy that fails fails a step that keeps no key and no record. A
/// local step that ran on a hit keeps the key of its record when it saw the same inputs and held them. Each other local
/// step publishes its run.
async fn ended(
    exec: &mut Exec<'_>,
    cx: &mut Cx<'_>,
    unpublished: &mut Unpublished,
    at: usize,
    (mut miss, ran): (Box<Miss>, Box<Ran>),
    (messages, duration): (Vec<Message>, u64),
) -> Result<Next, Failed> {
    let index = exec.lowering.len() + at;
    let token = ran.token.retained();
    let run = exec
        .observe_step(cx, index, &mut miss, *ran, (messages, duration))
        .await?;
    let Some(run) = run else {
        let dir = match exec.lowering.steps[at].shared {
            true => exec.store.path(&miss.dir),
            false => exec.doc_dir(),
        };
        let (name, to) = (exec.documents(at), dir.clone());
        let removed = cx
            .runtime()
            .blocking(usize::MAX, move || remove_pages(&to, &name))
            .await;
        removed.map_err(|error| vec![doc_error(&dir, &error)])?;
        return Ok(Next::Again);
    };
    let ran = Next::End(End::Ran);
    if exec.lowering.steps[at].shared {
        let out = match &exec.docs().group {
            Group::Miss(miss, _) => Some(exec.store.path(&miss.dir)),
            Group::Unkeyed | Group::Sealing(..) | Group::Sealed(_) => None,
        };
        let docs = exec.docs_mut();
        docs.ran.push((at, run));
        if let Some(out) = out.filter(|_| docs.ran.len() == docs.shared.len()) {
            if exec.doc_parts || exec.native_doc_index {
                let crates = exec.docs().shared.iter().map(|&at| exec.documents(at)).collect();
                indexes(exec, cx, &out, crates, &token).await?;
            }
            let removed = cx.runtime().blocking(0, move || {
                for file in ["help.html", "settings.html"] {
                    match std::fs::remove_file(out.join(file)) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                        _ => {}
                    }
                }
                Ok(())
            });
            removed.await.map_err(|error| vec![store_error(&error)])?;
        }
        return Ok(ran);
    }
    based(exec, cx, at, &token).await?;
    let docs = exec.docs_mut();
    if let Some(Ok(reused)) = docs.keyed[at].take() {
        let same = store::key(&reused.done.invocation, &run.observed.digest());
        let kept = run.verified
            && !matches!(run.purity, Purity::Impure(_))
            && [same, store::local(&same, &exec.workspace)].contains(&reused.key);
        let docs = exec.docs_mut();
        docs.keys[at] = Some(kept.then_some(reused.key));
        docs.results[at] = Some(reused.done);
        return Ok(ran);
    }
    let observed = (run.observed, run.purity);
    let published = exec.publish_step(
        cx,
        unpublished,
        index,
        *miss,
        observed,
        (run.diagnostics, run.duration, run.verified),
    );
    let (done, key) = published.await?;
    let docs = exec.docs_mut();
    docs.keys[at] = Some(key);
    docs.results[at] = Some(done);
    Ok(Next::End(End::Ran))
}

/// Selects the crates that must write pages under the documentation lock.
/// A matching group with separate rustdoc fragments keeps the pages of each unchanged crate.
/// A compiler with shared index writers restores their base before it runs the hot crates.
/// A new group or a missing state requires a fresh tree. With `--no-deps`, the state supplies the group.
async fn decide(exec: &mut Exec<'_>, cx: &mut Cx<'_>) -> Result<Next, Failed> {
    let (shared, docs) = (exec.docs().shared.clone(), exec.docs());
    // The tree of the group and its key. With no shared step, the group has no result.
    let group = match &docs.group {
        Group::Sealed(key) => (docs.results[shared[0]].as_ref()).map(|done| (exec.store.path(&done.dir), *key)),
        Group::Miss(miss, _) => Some((exec.store.path(&miss.dir), None)),
        Group::Unkeyed if shared.is_empty() => None,
        // The decision needs the key, which keys the group, and the seal waits for the end of the decision.
        Group::Unkeyed | Group::Sealing(..) => return Err(out_of_order("the decision out of the order of its group")),
    };
    let (steps, first, dir) = (&exec.lowering.steps, exec.lowering.len(), exec.public_docs());
    // The local steps that can run: each one of the request, and each crate of the state with a key that the context
    // documents.
    let local: Vec<usize> = (0..steps.len()).filter(|&at| !steps[at].shared).collect();
    let runs: Vec<usize> = (local.iter().copied()).filter(|&at| exec.docs().runs[at]).collect();
    let running: Vec<String> = runs.iter().map(|&at| exec.documents(at)).collect();
    // A lookup can find a record before we know whether the pages still exist. Each local step decides what to report.
    let mut changed = vec![false; steps.len()];
    let parts = exec.doc_parts;
    let reuse = docs.state.is_some();
    for &at in runs.iter().filter(|&&at| reuse && (steps[at].requested || parts)) {
        let index = first + at;
        let found = exec.lookup(cx, (index, exec.invocation(index)), Access::Build).await?;
        let name = exec.documents(at);
        let page = cx.get::<Written>(&dir.join(&name).join("index.html")).await?;
        let state = exec.docs().state.as_ref();
        let held = state.and_then(|state| state.key(&name)?.0).map(str::to_owned);
        let kept = (found.as_ref().ok()).is_some_and(|reused| held == Some(digits(&reused.key)));
        changed[at] =
            !(page.is_some() && kept) || parts && steps[at].after.iter().any(|&early| changed[early as usize]);
        exec.docs_mut().keyed[at] = Some(found);
    }
    // With `--no-deps`, the decision keeps the group of the state and does not compare it. A group with no record
    // holds only in this run, so it is no group of the state.
    let deps = !shared.is_empty() || steps.iter().all(|step| !step.shared);
    let key = group.as_ref().and_then(|(_, key)| *key);
    let docs = exec.docs();
    let held = docs.state.as_ref();
    let same = !deps || ((shared.is_empty() || key.is_some()) && held.is_some_and(|state| state.group == key));
    // The layer of a crate in the state: `None` for a crate that is new to it. A crate left when its step does not run:
    // the context no longer documents it, or it has no key and the request does not document it.
    let layer = |name: &str| held.and_then(|state| state.key(name)).map(|(_, hot)| hot);
    let left: Vec<String> = (held.iter().flat_map(|state| &state.crates))
        .filter(|(name, ..)| !running.contains(name))
        .map(|(name, ..)| name.clone())
        .collect();
    let ended = Next::End(End::Ran);
    // The tree of the group, its key, and its crates: those of the shared steps, or with `--no-deps`, those of the group
    // of the state, which the invocation record of the group names. With no record of that group, the tree is empty.
    let (tree, named, crates) = match (group, held.and_then(|state| state.group)) {
        (Some((tree, key)), _) => (Some(tree), key, shared.iter().map(|&at| exec.documents(at)).collect()),
        (None, Some(key)) if !deps => match exec.group_of(cx, key).await {
            Some((tree, crates)) => (Some(tree), Some(key), crates),
            None => (None, None, Vec::new()),
        },
        (None, _) => (None, None, Vec::new()),
    };
    let base = docs.base;
    let based = if let Some(state) = held.filter(|_| same) {
        let base = dir.join(if parts { PARTS } else { base });
        let wanted = parts.then(|| {
            crates
                .iter()
                .chain(state.crates.iter().map(|(name, ..)| name))
                .map(|name| std::ffi::OsString::from(format!("{name}.json")))
                .collect::<FastSet<_>>()
        });
        cx.runtime()
            .blocking(0, move || match wanted {
                Some(names) => complete_parts(&base, names),
                None => Ok(base.is_dir()),
            })
            .await
            .map_err(|error| vec![doc_error(&dir, &error)])?
    } else {
        false
    };
    if held.is_some_and(|state| state.group == named) && same && based && left.is_empty() && !changed.contains(&true) {
        exec.docs_mut().mode = Some(Mode::Nothing);
        return Ok(ended);
    }
    // A restore runs each crate of the state that is hot and that the context documents, and each new crate.
    let restored: Vec<bool> = if parts {
        changed.clone()
    } else {
        (0..steps.len())
            .map(|at| docs.runs[at] && !steps[at].shared && layer(&exec.documents(at)) != Some(false))
            .collect()
    };
    let restorable = parts || {
        let closed = (local.iter().copied())
            .filter(|&at| docs.runs[at] && !restored[at])
            .all(|at| steps[at].after.iter().all(|&early| !restored[early as usize]));
        (0..steps.len()).filter(|&at| changed[at]).all(|at| restored[at])
            && left.iter().all(|name| layer(name) == Some(true))
            && closed
    };
    let distinct_pages = || {
        // Rustdoc puts all source pages in `src`. Some volumes also fold case in crate directory names.
        let mut names = FastSet::default();
        crates
            .iter()
            .chain(&running)
            .chain(&left)
            .all(|name| !name.eq_ignore_ascii_case("src") && names.insert(name.to_ascii_lowercase()))
    };
    if let Some(state) = held.filter(|state| same && based && restorable && state.group == named && distinct_pages()) {
        cx.wrote(&dir.join(STATE))?;
        for &at in runs.iter().filter(|&&at| restored[at]) {
            cx.wrote(&dir.join(exec.documents(at)).join("index.html"))?;
        }
        // The page directories of each crate that runs and of each crate that left go.
        let compare = parts
            && left.is_empty()
            && runs
                .iter()
                .filter(|&&at| restored[at])
                .all(|&at| layer(&exec.documents(at)).is_some());
        let gone: Vec<String> = (runs.iter().filter(|&&at| restored[at]))
            .map(|&at| exec.documents(at))
            .chain(left)
            .collect();
        let kept: Vec<_> = crates.iter().cloned().chain(running.iter().cloned()).collect();
        let entry = (!parts).then(|| {
            shared_entry(
                crates
                    .into_iter()
                    .chain(state.crates.iter().map(|row| row.0.clone()))
                    .collect(),
            )
        });
        let to = dir.clone();
        let restored_dir = cx.runtime().blocking(usize::MAX, move || {
            remove(&to.join(STATE))?;
            if let Some(entry) = entry {
                fs::mirror(&to.join(base), &to, entry)?;
            } else {
                // Older compilers can use a base only when it still describes the retained pages.
                remove(&to.join(base))?;
            }
            let mut previous = compare.then(Vec::new);
            for name in &gone {
                remove_pages(&to, name)?;
                let part = to.join(PARTS).join(format!("{name}.json"));
                if let Some(saved) = &mut previous {
                    match record_digest(&part) {
                        Ok(digest) => saved.push((part.clone(), digest)),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => previous = None,
                        Err(error) => return Err(error),
                    }
                }
                remove(&part)?;
            }
            Ok(previous)
        });
        let previous = restored_dir.await.map_err(|error| vec![doc_error(&dir, &error)])?;
        let docs = exec.docs_mut();
        (docs.mode, docs.named, docs.hot, docs.released) = (Some(Mode::Restore), named, restored, true);
        docs.previous_parts = previous;
        docs.crates = kept;
        return Ok(ended);
    }
    // A rebuild with a state of this group makes each crate that changed hot, and each local crate that waits for one,
    // in plan order.
    let mut hot = vec![false; steps.len()];
    if !parts && held.is_some() && same {
        for &at in &runs {
            hot[at] = changed[at] || steps[at].after.iter().any(|&early| hot[early as usize]);
        }
    }
    // A single final crate already needs every other local crate. Its first edit can keep their index base.
    if !parts
        && held.is_none()
        && let Some((&last, earlier)) = runs.split_last()
        && earlier
            .iter()
            .all(|&at| u32::try_from(at).is_ok_and(|at| steps[last].after.binary_search(&at).is_ok()))
    {
        hot[last] = true;
    }
    let cold = runs.iter().filter(|&&at| !hot[at]).count();
    let crates = (crates.into_iter()).chain(runs.iter().map(|&at| exec.documents(at)));
    let crates: Vec<String> = crates.collect();
    cx.wrote(&dir.join(STATE))?;
    for &at in &runs {
        cx.wrote(&dir.join(exec.documents(at)).join("index.html"))?;
    }
    if docs.prepared.is_none() {
        let to = dir.clone();
        let publishing = Publishing::start(cx);
        let placed = cx.runtime().blocking(usize::MAX, move || {
            let _publishing = publishing;
            remove(&to.join(STATE))?;
            match tree {
                Some(tree) => {
                    std::fs::create_dir_all(&to)?;
                    fs::copy_stored(&tree, &tree, &to)
                }
                None => {
                    remove(&to)?;
                    std::fs::create_dir_all(&to)
                }
            }
        });
        placed.await.map_err(|error| vec![doc_error(&dir, &error)])?;
    }
    let docs = exec.docs_mut();
    (docs.mode, docs.named, docs.hot, docs.cold) = (Some(Mode::Rebuild), named, hot, cold);
    docs.crates = crates;
    // With no cold crate to run, the base is the tree of the group.
    if !parts && cold == 0 {
        copy_base(exec, cx).await?;
        exec.docs_mut().released = true;
    }
    Ok(ended)
}

/// A missing or extra fragment requires a fresh tree. One directory listing checks all crate names.
fn complete_parts(dir: &Path, mut names: FastSet<std::ffi::OsString>) -> std::io::Result<bool> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if !names.remove(&entry.file_name()) || !entry.file_type()?.is_file() {
            return Ok(false);
        }
    }
    Ok(names.is_empty())
}

/// The digest of the index record that rustdoc wrote for one crate at `path` (`--write-doc-meta-dir`), without the value
/// of its `crates_index`. Rustdoc lists there each crate that `crates.js` of the doc directory names when it runs. So
/// that value follows the directory and not the crate. A restore compares the digest before and after the run of the
/// crate. The merged indexes hold each crate of the state, so a record that differs only there needs no merge. A
/// record that is no JSON object, or that has no such member, gives the digest of its bytes. So does a record past the
/// size limit of the reader.
fn record_digest(path: &Path) -> std::io::Result<B3> {
    use crate::format::json::{Event, Reader};
    use std::io::Read as _;

    let limit = crate::format::MAX_BYTES;
    let mut record = Vec::new();
    std::fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut record)?;
    if record.len() > limit {
        return fs::digest(path);
    }
    let list = || {
        let mut reader = Reader::new(&record).ok()?;
        if reader.next_event().ok()? != Some(Event::ObjectStart) {
            return None;
        }
        while let Some(key) = reader.next_key()? {
            let start = reader.offset();
            reader.skip_value().ok()?;
            if key == "crates_index" {
                return Some((record.get(..start)?, record.get(reader.offset()..)?));
            }
        }
        None
    };
    Ok(match list() {
        Some((before, after)) => {
            let mut hash = crate::digest::B3Stream::default();
            hash.update(before);
            hash.update(after);
            hash.digest()
        }
        None => B3::of(&record),
    })
}

/// Removes the file or the directory `path`, when it is there.
fn remove(path: &Path) -> std::io::Result<()> {
    match fs::remove_protected(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Removes the pages of the crate `name` from the doc tree `dir`.
fn remove_pages(dir: &Path, name: &str) -> std::io::Result<()> {
    remove(&dir.join(name))?;
    remove(&dir.join("src").join(name))
}

/// Counts the end of the step at `at` of a rebuild, when it is cold. After the last cold step, the base takes the
/// shared entries of the doc directory, and the hot steps can start.
async fn based(exec: &mut Exec<'_>, cx: &mut Cx<'_>, at: usize, token: &rt::Token) -> Result<(), Failed> {
    if exec.doc_parts {
        return Ok(());
    }
    let docs = exec.docs_mut();
    if docs.mode != Some(Mode::Rebuild) || docs.hot[at] {
        return Ok(());
    }
    let Some(cold) = docs.cold.checked_sub(1) else {
        return Err(out_of_order("a cold step of `sr doc` after the base"));
    };
    docs.cold = cold;
    if cold == 0 {
        if exec.native_doc_index {
            indexes(exec, cx, &exec.doc_dir(), exec.docs().crates.clone(), token).await?;
        }
        copy_base(exec, cx).await?;
        exec.docs_mut().released = true;
    }
    Ok(())
}

/// Combines the index records in crate-name order. A fresh directory removes fragments left by an earlier index.
/// The merger can hold the documentation lock for at most one hour.
async fn indexes(
    exec: &Exec<'_>,
    cx: &Cx<'_>,
    dir: &Path,
    crates: Vec<String>,
    token: &rt::Token,
) -> Result<(), Failed> {
    let failed = |error| vec![doc_error(dir, &error)];
    if exec.native_doc_index {
        let target = dir.to_owned();
        return cx
            .runtime()
            .blocking(usize::MAX, move || stable_indexes(&target))
            .await
            .map_err(failed);
    }
    let merged = dir.join(".subrosa/merged");
    let target = merged.clone();
    cx.runtime()
        .blocking(0, move || {
            remove(&target)?;
            std::fs::create_dir_all(target)
        })
        .await
        .map_err(failed)?;
    let args = vec![
        "-Zunstable-options".into(),
        "--edition=2024".into(),
        "--read-doc-meta-dir".into(),
        dir.join(PARTS).into_os_string(),
        "-o".into(),
        merged.clone().into_os_string(),
    ];
    let env = exec.host.iter().chain(&exec.entries).cloned().collect();
    let spec = crate::sys::process::ProcessSpec {
        deadline: Some(std::time::Duration::from_secs(3600)),
        stdout: false,
        ..crate::sys::process::ProcessSpec::new(
            exec.compiler(exec.lowering.steps[0].unit.index()).tool("rustdoc"),
            args,
            env,
            exec.root.clone(),
        )
    };
    let result = crate::sys::process::run(cx.runtime(), &spec, token, std::future::pending(), |_| {})
        .await
        .map_err(failed)?;
    if result.status != Status::Exited(0) {
        let detail = match result.stderr.end() {
            end if end.is_empty() => result.status.ended(spec.deadline),
            end => end,
        };
        return Err(failed(std::io::Error::other(detail)));
    }
    let to = dir.to_owned();
    cx.runtime()
        .blocking(usize::MAX, move || {
            fs::publish_indexes(&merged, &to, shared_entry(crates))?;
            remove(&merged)
        })
        .await
        .map_err(failed)
}

/// Publishes the stable compiler's search columns after all writers of the layer finish.
/// The old root stays readable until every fragment of the new root exists.
fn stable_indexes(dir: &Path) -> std::io::Result<()> {
    use std::io::{self, Read as _};

    fn read(path: &Path) -> io::Result<Vec<u8>> {
        let limit = crate::format::MAX_BYTES;
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "rustdoc index file exceeds the size limit",
            ));
        }
        Ok(bytes)
    }

    let search = dir.join("search.index");
    let root = read(&search.join("root.js"))?;
    let filename = |hash: [u8; 5]| {
        let [a, b, c, d, e] = hash;
        format!("{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}.js")
    };
    let result = crate::format::rustdoc::canonicalize(
        &root,
        |column, hash| read(&search.join(column).join(filename(hash))),
        |column, hash, data| {
            let column = search.join(column);
            let file = filename(hash);
            match read(&column.join(&file)) {
                Ok(old) if old == data => Ok(()),
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "two rustdoc fragments have the same name",
                )),
                Err(error) if error.kind() == io::ErrorKind::NotFound => fs::write_whole(&column, &file, data),
                Err(error) => Err(error),
            }
        },
    )?;
    if result.root != root {
        fs::write_whole(&search, "root.js", &result.root)?;
    }
    for (column, hash) in result.obsolete {
        std::fs::remove_file(search.join(column).join(filename(hash)))?;
    }
    // These two pages serve every crate. The native metadata merger leaves their current crate empty.
    for page in ["help.html", "settings.html"] {
        let original = match read(&dir.join(page)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let mut html = String::from_utf8(original).map_err(io::Error::other)?;
        let field = " data-current-crate=\"";
        if let Some(at) = html.find("<meta name=\"rustdoc-vars\"")
            && let Some((tag, _)) = html.get(at..).and_then(|tail| tail.split_once('>'))
            && let Some(field_at) = tag.find(field)
            && let start = field_at + field.len()
            && let Some((value, _)) = tag.get(start..).and_then(|tail| tail.split_once('"'))
            && !value.is_empty()
        {
            html.replace_range(at + start..at + start + value.len(), "");
            fs::write_whole(dir, page, html.as_bytes())?;
        }
    }
    Ok(())
}

/// Copies the shared entries of the doc directory of a rebuild of `exec` into its base.
async fn copy_base(exec: &Exec<'_>, cx: &mut Cx<'_>) -> Result<(), Failed> {
    let (dir, entry) = (exec.doc_dir(), shared_entry(exec.docs().crates.clone()));
    let (from, to) = (dir.clone(), dir.join(exec.docs().base));
    let copied = cx.runtime().blocking(usize::MAX, move || fs::mirror(&from, &to, entry));
    copied.await.map_err(|error| vec![doc_error(&dir, &error)])
}

/// Whether an entry at the top of the doc directory is a shared entry: each entry but `.subrosa`, `src`, and the
/// directory of a crate of `crates`, the crates of the tree of the group and the local crates. The base holds only
/// shared entries.
fn shared_entry(mut crates: Vec<String>) -> impl Fn(&std::ffi::OsStr) -> bool + Send + 'static {
    // A short list costs less to scan than to sort and search for every directory entry.
    let indexed = crates.len() >= 64;
    if indexed {
        crates.sort_unstable();
    }
    move |name| {
        name != ".subrosa"
            && name != "src"
            && if indexed {
                crates
                    .binary_search_by(|krate| std::ffi::OsStr::new(krate).cmp(name))
                    .is_err()
            } else {
                !crates.iter().any(|krate| name == krate.as_str())
            }
    }
}

/// The seal of the group, once each shared step ended. After a hit of the key, it has nothing to record. After a miss,
/// the records of the group take the runs: the observed sets of the runs, merged in plan order, the diagnostics of each
/// step, and the sum of their durations. A group that keeps no record holds only in this run.
fn seal(exec: &mut Exec<'_>) -> Result<Next, Failed> {
    let docs = exec.docs_mut();
    let mut miss = match std::mem::replace(&mut docs.group, Group::Unkeyed) {
        Group::Miss(miss, _) => miss,
        Group::Sealed(key) => {
            docs.group = Group::Sealed(key);
            return Ok(no_run());
        }
        // The seal needs the key, which keys the group, and each shared step, which runs before the seal.
        Group::Unkeyed | Group::Sealing(..) => return Err(out_of_order("the seal of a group out of order")),
    };
    let (mut diagnostics, mut duration, mut purity) = (Vec::new(), 0, Purity::Tracked);
    let mut ran = std::mem::take(&mut docs.ran);
    ran.sort_unstable_by_key(|&(at, _)| at);
    let (observed, verified) = observations(&ran);
    for (_, run) in ran {
        purity = least(purity, run.purity);
        diagnostics.extend(run.diagnostics);
        duration += run.duration;
    }
    if exec.docs().cold_claim.is_some() {
        miss.invocation = invocation(exec);
    }
    let first = exec.lowering.len();
    let shared = &exec.docs().shared;
    miss.lines = (shared.iter().zip(&exec.docs().invocations))
        .map(|(&at, invocation)| {
            let unit = exec.lowering.steps[at].unit.index();
            group_line(&exec.documents(at), &exec.lowering.version(unit), invocation)
        })
        .collect();
    miss.consumed = (shared.iter())
        .flat_map(|&at| exec.consumed(first + at))
        .map(|(_, digest)| digest)
        .collect();
    let (invocation, digest) = (miss.invocation, observed.digest());
    exec.docs_mut().group = Group::Sealing(miss.dir.clone(), verified);
    let publication = publication(*miss, (observed, purity), (diagnostics, duration, verified));
    Ok(Next::Seal(publication, invocation, digest))
}

/// The end of the publication of the seal of the group, with the invocation and observed digests of the group. A
/// rebuild that took the tree of the runs before the end names the key in the state when the record holds that tree.
async fn sealed(
    exec: &mut Exec<'_>,
    cx: &mut Cx<'_>,
    digests: (B3, B3),
    stage: std::io::Result<Stage>,
) -> Result<Next, Failed> {
    let Group::Sealing(ran, verified) = std::mem::replace(&mut exec.docs_mut().group, Group::Unkeyed) else {
        return Err(out_of_order("the end of a seal that did not start"));
    };
    let head = exec.docs().shared[0];
    let (done, key) = exec
        .published(cx, exec.lowering.len() + head, (digests.0, digests.1, verified), stage)
        .await?;
    if key.is_none() {
        cx.get::<Drift>(&exec.store.path(&done.dir)).await?;
    }
    let docs = exec.docs_mut();
    if docs.mode == Some(Mode::Rebuild) {
        docs.named = key.filter(|_| done.dir == ran);
    }
    (docs.results[head], docs.group) = (Some(done), Group::Sealed(key));
    docs.cold_claim = None;
    Ok(Next::End(End::Ran))
}

/// Writes the doc state after the last local step of the doc request of `exec`. Then it
/// lets the claim of the doc directory go. The state takes the layer of each local step that ran, and its key when the
/// store records it. A step with no record has no key and reads `Drift`, so the next build decides the doc directory
/// again. A restore keeps each other crate of the old state whose step can run. A hot step of a restore that gave no
/// run stays in the state with no key, because the doc directory can hold its pages. A rebuild ends only when each of
/// its local steps ran, so a failed rebuild leaves no state.
pub(super) async fn finish(cx: &mut Cx<'_>, exec: &mut Exec<'_>, success: bool) -> Result<(), Failed> {
    let dir = exec.public_docs();
    let docs = exec.docs();
    if !success && docs.prepared.is_some() {
        return Ok(());
    }
    let mode = match docs.mode {
        None => return Ok(()),
        Some(Mode::Nothing) => {
            let docs = exec.docs_mut();
            (docs.claim, docs.ended) = (None, true);
            return Ok(());
        }
        Some(mode) => mode,
    };
    let merge = if exec.doc_parts {
        let lock = dir.join(".lock");
        match exec.docs_mut().previous_parts.take() {
            None => true,
            Some(parts) => cx
                .runtime()
                .blocking(0, move || {
                    for (path, old) in parts {
                        if record_digest(&path)? != old {
                            return Ok(true);
                        }
                    }
                    // The crate writers left their lock. A fresh index publication removes it.
                    remove(&lock)?;
                    Ok(false)
                })
                .await
                .map_err(|error| vec![doc_error(&dir, &error)])?,
        }
    } else {
        exec.native_doc_index && (mode == Mode::Restore || exec.docs().hot.iter().any(|&hot| hot))
    };
    let docs = exec.docs();
    if merge {
        let token = cx
            .runtime()
            .tokens()
            .acquire()
            .await
            .map_err(|error| vec![store_error(&error)])?;
        let _publishing = Publishing::start(cx);
        indexes(exec, cx, &exec.doc_dir(), docs.crates.clone(), &token).await?;
    }
    let steps = &exec.lowering.steps;
    let documented: Vec<String> = (0..steps.len()).map(|at| exec.documents(at)).collect();
    let running: Vec<&String> = (0..steps.len())
        .filter(|&at| docs.runs[at])
        .map(|at| &documented[at])
        .collect();
    let crates = match (mode, &docs.state) {
        (Mode::Restore, Some(state)) => (state.crates.iter())
            .filter(|(name, ..)| running.contains(&name))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    let mut state = State {
        group: docs.named,
        crates,
    };
    let mut pages = Vec::new();
    let ran =
        (0..steps.len()).filter(|&at| !steps[at].shared && docs.runs[at] && (mode == Mode::Rebuild || docs.hot[at]));
    for at in ran {
        let name = &documented[at];
        state.crates.retain(|(known, ..)| known != name);
        let page = dir.join(name).join("index.html");
        let hot = exec.docs().hot[at];
        match exec.docs().keys[at] {
            Some(Some(key)) => state.crates.push((name.clone(), Some(digits(&key)), hot)),
            None if mode == Mode::Rebuild => return Ok(()),
            // A run with no record, or a step of a restore that gave no run: the doc directory can hold its pages, so
            // the state names it with no key.
            Some(None) | None => {
                state.crates.push((name.clone(), None, hot));
                cx.get::<Drift>(&page).await?;
            }
        }
        pages.push(page);
    }
    state.crates.sort();
    let (below, text) = (exec.doc_dir().join(".subrosa"), state.text());
    let prepared = exec.docs_mut().prepared.take();
    let public = dir.clone();
    let wrote = cx.runtime().blocking(text.len(), move || {
        std::fs::create_dir_all(&below)?;
        fs::write_whole(&below, "state", text.as_bytes())?;
        if let Some(private) = prepared {
            std::fs::rename(&private.0, public)?;
        }
        Ok(())
    });
    wrote.await.map_err(|error| vec![doc_error(&dir, &error)])?;
    cx.renew::<Written>(&dir.join(STATE)).await?;
    for page in &pages {
        cx.renew::<Written>(page).await?;
    }
    let docs = exec.docs_mut();
    (docs.claim, docs.ended) = (None, true);
    Ok(())
}

/// The page of the first root crate of the doc request `docs`, in the doc directory of the output directory `out`
/// ([`crate::project::Root::out`]) for `target`. The first root crate is that of `cargo doc`, which sorts its root units. It is
/// of the first package by name that the request names: its library, else its first binary by name.
pub(crate) fn page(
    (units, lowering, docs): (&Units, &Lowering, &crate::plan::Docs),
    names: &Interner,
    (out, target): (&Path, Option<&str>),
) -> Option<PathBuf> {
    let documented =
        |unit: &Id<Unit>| (lowering.steps.iter()).any(|step| step.unit == *unit && step.requested && !step.shared);
    let first = (units.roots.iter().filter(|unit| documented(unit)))
        .map(|unit| &units.units[unit.index()])
        .map(|u| (names.text(u.package), !u.kind.is_library(), names.text(u.krate)))
        .filter(|(package, ..)| docs.names(package))
        .min()?;
    let krate = crate_name(first.2);
    Some(
        super::target_dir(out, target, "dev")
            .with_file_name("doc")
            .join(&*krate)
            .join("index.html"),
    )
}

/// Keeps the first observation of each kind in plan order. Conflicting values prevent reuse of the group.
fn observations(ran: &[(usize, Run)]) -> (Observed, bool) {
    let mut group = Observed::default();
    let (mut paths, mut variables) = (FastMap::default(), FastMap::default());
    let mut verified = true;
    for (_, run) in ran {
        verified &= run.verified;
        for path @ (name, look, value) in &run.observed.paths {
            if let Some(previous) = paths.insert((name, look), value) {
                verified &= previous == value;
            } else {
                group.paths.push(path.clone());
            }
        }
        for variable @ (name, value) in &run.observed.env {
            if let Some(previous) = variables.insert(name, value) {
                verified &= previous == value;
            } else {
                group.env.push(variable.clone());
            }
        }
    }
    (group, verified)
}

/// The purity of the group of two steps of purity `a` and `b`: that of the less pure one.
fn least(a: Purity, b: Purity) -> Purity {
    let rank = |purity: &Purity| match purity {
        Purity::Tracked => 0,
        Purity::ToolBound => 1,
        Purity::Local(_) => 2,
        Purity::Impure(_) => 3,
    };
    if rank(&b) > rank(&a) { b } else { a }
}

/// SR5065: the build waits for the claim of the doc directory `dir`, which another `sr doc` holds.
fn busy(dir: &Path) -> Diagnostic {
    Diagnostic::warning("SR5065", "work waits for the doc directory")
        .note(format!("another `sr doc` writes `{}`", dir.display()))
        .help("subrosa continues when that run ends")
}

/// SR5066: the key of the group waits for its claim, which another `sr doc` holds while it documents the same
/// dependencies.
pub(super) fn waits() -> Diagnostic {
    Diagnostic::warning("SR5066", "work waits for the docs of the dependencies")
        .note("another `sr doc` documents the same dependencies")
        .help("subrosa continues when that run records those docs or gives them up")
}

/// SR9001: a hot step of a rebuild still waits for the base when its build ends.
pub(super) fn waits_at_the_end() -> Failed {
    out_of_order("the end of a build of `sr doc` before a hot step that waits for the base")
}

/// SR9001: a doc node ran in a state that its needs rule out (`what`).
fn out_of_order(what: &str) -> Failed {
    vec![Diagnostic::error("SR9001", format!("{what} ran"))]
}

/// SR5013: a write into the doc directory `dir` failed.
fn doc_error(dir: &Path, error: &std::io::Error) -> Diagnostic {
    Diagnostic::error(
        "SR5013",
        format!("cannot write the doc directory `{}`: {error}", dir.display()),
    )
    .help("make the directory writable, then run `sr doc` again")
}

/// What the run of one step gave.
struct Run {
    observed: Observed,
    purity: Purity,
    diagnostics: Vec<Reported>,
    duration: u64,
    /// Whether its inputs held while it ran.
    verified: bool,
}

impl Exec<'_> {
    /// The doc request of the build, which [`wanted`] made before the schedule.
    pub(super) fn docs(&self) -> &Docs {
        self.docs
            .as_ref()
            .expect("a doc request keeps its doc state through its build")
    }

    pub(super) fn docs_mut(&mut self) -> &mut Docs {
        self.docs
            .as_mut()
            .expect("a doc request keeps its doc state through its build")
    }

    /// The index of the doc node `node` in the schedule. The nodes of a doc request follow the actions: a doc request
    /// has no run units.
    pub(super) fn node(&self, node: Node) -> usize {
        let steps = self.lowering.steps.len();
        self.lowering.len()
            + match node {
                Node::Step(at) => at,
                Node::Key => steps,
                Node::Seal => steps + 1,
                Node::Decision => steps + 2,
            }
    }

    fn public_docs(&self) -> PathBuf {
        self.target.with_file_name("doc")
    }

    /// All local writers see the same dependency pages through `Symbol::Doc`.
    pub(super) fn doc_dir(&self) -> PathBuf {
        match self.docs.as_ref().and_then(|docs| docs.prepared.as_ref()) {
            Some(private) => private.0.clone(),
            None => self.public_docs(),
        }
    }

    /// The crate name of step `at`, which names its directory in the doc directory.
    fn documents(&self, at: usize) -> String {
        let names = self.names.read();
        crate_name(names.text(self.units.units[self.lowering.steps[at].unit.index()].krate)).into_owned()
    }

    /// The tree of the group of the key `key`, as an input of the build, and the crate of each of its steps, which its
    /// invocation record names. `None` when the store does not hold its records or its tree.
    async fn group_of(&self, cx: &mut Cx<'_>, key: B3) -> Option<(PathBuf, Vec<String>)> {
        let store = self.store.clone();
        let read = cx.runtime().blocking(0, move || {
            let (owner, recorded) = store.result_with_owner(&key)?;
            let (lines, _) = store.invocation(&owner)?;
            Some((recorded, lines))
        });
        let (recorded, lines) = read.await?;
        let crates = lines.iter().map(|line| crate_of(line).to_owned()).collect();
        self.kept(cx, &key, &recorded, false)
            .await
            .ok()?
            .then(|| (self.store.path(&recorded.dir), crates))
    }

    /// The run of a step whose key has no record, in a new output directory named by its prediction. Its invocation
    /// record takes the text `lines`, and its run record the digest of each output in `consumed`. It gets the variables
    /// `declared` of the shell.
    async fn miss(
        &mut self,
        cx: &mut Cx<'_>,
        keyed: Keyed,
        (lines, consumed, declared): (Vec<String>, Vec<B3>, Vec<(String, OsString)>),
    ) -> Result<Box<Miss>, Failed> {
        // The operation comes first, so no directory stays that no node holds.
        self.begun(cx).await?;
        let (store, prediction) = (self.store.clone(), keyed.prediction);
        let dir = (cx
            .runtime()
            .blocking(0, move || store.create_out(&prediction, false))
            .await)
            .map_err(|error| vec![store_error(&error)])?;
        let mut miss = self.run_in(cx, dir, keyed.invocation, declared).await?;
        (miss.consumed, miss.lines, miss.sets) = (consumed, lines, keyed.sets);
        Ok(miss)
    }

    /// The run of a step of the invocation digest `invocation` in the output directory `dir`. That is the directory of the
    /// group, that of the record of its key, or a new one. It gets the variables `declared` of the shell. It has no claim,
    /// and no invocation record.
    async fn run_in(
        &mut self,
        cx: &mut Cx<'_>,
        dir: String,
        invocation: B3,
        declared: Vec<(String, OsString)>,
    ) -> Result<Box<Miss>, Failed> {
        let operation = self.begun(cx).await?;
        Ok(Box::new(Miss {
            team: None,
            invocation,
            claim: None,
            left: Default::default(),
            started: Default::default(),
            dir,
            consumed: Vec::new(),
            runs: Vec::new(),
            operation,
            lines: Vec::new(),
            declared,
            source_files: Vec::new(),
            lacked: Vec::new(),
            metadata: None,
            copy: None,
            place: None,
            slot: None,
            relative_out: None,
            trace: None,
            programs: None,
            rule: Default::default(),
            #[cfg(windows)]
            draft: None,
            workspace: self.workspace.clone(),
            sets: Vec::new(),
            proof: false,
        }))
    }

    /// What the run of step `index` in `miss` gave, or `None` when it must start again ([`Exec::lacks`]). The report takes
    /// its diagnostics. A step that fails names its crate in the report, so the build fails with SR5003.
    async fn observe_step(
        &mut self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &mut Miss,
        ran: Ran,
        (messages, duration): (Vec<Message>, u64),
    ) -> Result<Option<Run>, Failed> {
        let mut emitted = Emitted::default();
        for message in messages {
            match message {
                Message::Diagnostic(reported) => emitted.rendered.push(reported),
                Message::Text(line) => emitted.say(&line),
                Message::Artifact(_) => {}
            }
        }
        let status = match ran.ended {
            Ok(result) => result.status,
            Err(error) => return Err(vec![error]),
        };
        if status != Status::Exited(0) {
            let mut missing = ran.missing;
            missing.extend(super::schedule::undefined(&emitted.rendered));
            if self.lacks(cx, index, missing.iter().map(|(name, late)| (name, *late))) {
                return Ok(None);
            }
            self.rendered(cx, index, &emitted.rendered, None);
            let name = self.documents(index - self.lowering.len());
            let unsaid: Vec<String> = (emitted.unsaid(status).into_iter())
                .chain(self.refusal(index, &ran.refused))
                .map(|unsaid| format!("`{name}` {unsaid}"))
                .collect();
            report(cx, |report| {
                report.failed.push(name);
                report.unsaid.extend(unsaid);
            });
            return Err(Vec::new());
        }
        let process = (None, &emitted.rendered[..], false);
        let Some((observed, purity, (traced, opens))) = self.observe(cx, index, miss, process, None).await? else {
            return Ok(None);
        };
        self.rendered(cx, index, &emitted.rendered, None);
        let drifted = match traced {
            Some(path) => Some((path, true)),
            None => self.drifted(cx, miss, &observed, &opens).await?,
        };
        let verified = drifted.is_none();
        self.drift.extend(drifted.map(|(path, moved)| (index, path, moved)));
        Ok(Some(Run {
            observed,
            purity,
            diagnostics: emitted.rendered,
            duration,
            verified,
        }))
    }

    /// Publishes the run in `miss` of the step `index`: it seals the output directory, and writes the records with the
    /// `diagnostics` of the run and its `duration` in microseconds ([`publication`], then [`Self::published`]).
    async fn publish_step(
        &mut self,
        cx: &mut Cx<'_>,
        unpublished: &mut Unpublished,
        index: usize,
        miss: Miss,
        observed: (Observed, Purity),
        (diagnostics, duration, verified): (Vec<Reported>, u64, bool),
    ) -> Result<(Done, Option<B3>), Failed> {
        let (invocation, digest) = (miss.invocation, observed.0.digest());
        let publication = publication(miss, observed, (diagnostics, duration, verified));
        let runtime = cx.runtime().clone();
        let stage = self.publish(&runtime, publication, None, Some(unpublished)).await;
        self.published(cx, index, (invocation, digest, verified), stage).await
    }

    /// Takes the `stage` of the publication of the step `index`, whose run of `invocation` observed `digest`. The record
    /// that the key has wins, and another tree for one key is a finding (SR5005). Gives the result of the step, and its
    /// key when the store has its record: a run that held its inputs (`verified`), and is not impure.
    async fn published(
        &mut self,
        cx: &mut Cx<'_>,
        index: usize,
        (invocation, digest, verified): (B3, B3, bool),
        stage: std::io::Result<Stage>,
    ) -> Result<(Done, Option<B3>), Failed> {
        let stage = stage.map_err(|error| vec![store_error(&error)])?;
        let (winner, tree, written, listing) = match stage {
            Stage::Recorded(winner, tree, written, listing, ..) => (winner, tree, written, listing),
            // A publication that records never stops at its seal.
            Stage::Sealed(_) => {
                let error = std::io::Error::other("the publication of a step stopped at its seal");
                return Err(vec![store_error(&error)]);
            }
        };
        self.written.extend(written);
        if winner.tree != tree {
            report(cx, |report| report.findings.push((index, winner.tree, tree)));
        }
        if let Some(listing) = listing {
            cx.listed(self.store.path(&winner.dir), listing).await;
        }
        self.kept(cx, &store::key(&invocation, &digest), &winner, true).await?;
        let key = (winner.publication_key(&invocation, &self.workspace)).filter(|_| verified);
        Ok((self.done(index, (invocation, digest), winner), key))
    }
}

/// The publication of the run in `miss` that observed `observed`, with the `diagnostics` of the run and its `duration`
/// in microseconds. A run that held its inputs is `verified`.
fn publication(
    miss: Miss,
    observed: (Observed, Purity),
    (diagnostics, duration, verified): (Vec<Reported>, u64, bool),
) -> Box<Publication> {
    Publication::new(
        miss,
        observed,
        (Vec::new(), diagnostics, (duration, 0)),
        None,
        (verified, None, None, false),
    )
}
