//! The lock of a domain. [`Locked`] replays the lock when its inputs match the request. Otherwise, it
//! resolves with the locked versions as preferences, writes the lock, and returns it.
//!
//! Replay compares the canonical lock inputs and checks the current path manifests. A local proof
//! covers constraints that the lock omits. Replay reads no index file.

mod tools;
pub(crate) use tools::{Declaration as ToolDeclaration, ToolBindings, ToolSolution};

use std::{
    borrow::Cow,
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

use super::{Conflict, Explanation, Key, Logged, Prefer, Request, ResolveRequest, Solution, Stats, Stop};
use crate::{
    diagnostic::{Diagnostic, Severity},
    digest::{B3, Domain, Encoder},
    engine::{
        Cx, Failure, Query, Value,
        inputs::{Drift, Written},
        resource,
    },
    format::{
        lock::{self, Lock, Member, Options, Package, Read},
        log::Publisher,
        semver::{Bucket, Version, VersionReq},
        state::{Decoder, Persist, Writer, persist},
        toml::{self, Date},
    },
    model::{
        Interner, Names, Sym,
        hash::{FastMap, FastSet},
    },
    project::{self, Allowance, Dep, DepClass, GitRef, Patch, Root, Scope, Source, Target},
    source::{Asking, CRATES_IO, Indexed, Location, Metadata, Origins, path_candidate},
    store::{Notes, Store},
    sys::fs::{Edit, Paths},
    vcs::Revision,
};

/// The settings of the resolves of a run, and what they report, which the values of [`Locked`] do not hold. The
/// operation lends it (`Engine::lend`). Where metadata comes from is no input of a lock: a replay reads none.
#[derive(Debug, Default)]
pub struct Report {
    /// The option that forbids a change of a lock, so a needed one is SR6008: `--locked`, or `--set` of a key of the root
    /// manifest, which changes no file.
    pub locked: Option<&'static str>,
    /// The resolution instant of the operation, in seconds since the Unix epoch.
    pub now: i64,
    /// The machine key `jobs`: the most index files that the metadata service reads at once, else one for each token.
    pub jobs: Option<usize>,
    /// The packages that `sr update` names, or `[]` for each package: their locked versions can leave the index.
    pub update: Option<Vec<String>>,
    /// Each lock that a run wrote.
    pub resolved: Vec<Resolved>,
}

/// Hold domain lock edits until the caller validates the complete publication.
#[derive(Default)]
pub(crate) struct UpdateEdits(pub(crate) Vec<Edit>);

/// One resolve that wrote a lock.
#[derive(Debug)]
pub struct Resolved {
    /// The lock file, relative to the root.
    pub file: String,
    /// Each record that changed, by identity.
    pub moves: Vec<Move>,
    /// The warnings of the filters and the policy.
    pub warnings: Vec<Diagnostic>,
    /// What its solves did: `default` and each `msrv` solution, added.
    pub stats: Stats,
    /// Each input of the lock that differs from the request, which made the resolve run. Empty for a
    /// draft of a lock that replays.
    pub changed: Vec<String>,
    /// The patch bindings of this lock.
    pub patches: Vec<(String, String)>,
}

/// A record of a lock that a resolve changed: added, removed, or moved to another version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    /// Its identity.
    pub identity: String,
    /// The version that the lock held.
    pub from: Option<Version>,
    /// The version that the new lock holds.
    pub to: Option<Version>,
    /// For a move to a version, the newest version of its bucket that the age or the build toolchain held back, and
    /// why.
    pub held: Option<String>,
    /// For a move of an import, why the version of `Cargo.lock` moves: the lines of the proof that keeps it out.
    pub cause: Vec<String>,
}

/// The record of the exact stable toolchain of one `rust-version` in `subrosa.lock`, keyed by the root and the
/// release. A lock that lacks it takes it from the channel manifest of the release in the dist, unless a machine key
/// names a local toolchain for the release. `None` with neither. SR6008 for that change under `--locked`.
#[derive(Debug)]
pub struct Minimum;

impl Query for Minimum {
    const NAME: &'static str = "Minimum";
    type Key = (Root, Version);
    type Value = Option<lock::Toolchain>;

    async fn compute(cx: &mut Cx<'_>, (root, bound): &(Root, Version)) -> Result<Option<lock::Toolchain>, Failure> {
        let lock = settle(cx, root, 0, Settle::Minimum(bound)).await?;
        Ok((lock.msrv.iter()).find(|minimum| minimum.release == *bound).cloned())
    }
}

/// The record of the toolchain of the `nightly` role in `subrosa.lock`, keyed by the root. A lock that
/// lacks it takes it from the dist: the channel manifest of the input `[toolchain] nightly`. A machine key that names a
/// local toolchain for the input takes its place. `None` with neither, and for a root whose build toolchain is a
/// nightly. SR6008 for that change under `--locked`.
#[derive(Debug)]
pub struct Nightly;

impl Query for Nightly {
    const NAME: &'static str = "Nightly";
    type Key = Root;
    type Value = Option<lock::Toolchain>;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Option<lock::Toolchain>, Failure> {
        let lock = settle(cx, root, 0, Settle::Nightly).await?;
        Ok(lock.nightly.map(|nightly| *nightly))
    }
}

/// The lock of one domain, keyed by the root and the index of the domain. A lock of bytes that the store
/// has not checked resolves again against the index, and holds when the resolve gives it back.
#[derive(Debug)]
pub struct Locked;

impl Query for Locked {
    const NAME: &'static str = "Locked";
    type Key = (Root, usize);
    type Value = Lock;

    async fn compute(cx: &mut Cx<'_>, (root, domain): &(Root, usize)) -> Result<Lock, Failure> {
        settle(cx, root, *domain, Settle::Lock).await
    }
}

/// The lock of one domain as a plan reads it, keyed by the root and the index of the domain. A lock
/// with matching inputs replays without an index read, even before the store checks its bytes. The plan checks each
/// edge that it reads. Else it settles as [`Locked`] does.
#[derive(Debug)]
pub struct Replayed;

impl Query for Replayed {
    const NAME: &'static str = "Replayed";
    type Key = (Root, usize);
    type Value = Lock;

    async fn compute(cx: &mut Cx<'_>, (root, domain): &(Root, usize)) -> Result<Lock, Failure> {
        // Import validates even a previously unseen lock. Its export reads the same solution.
        let how = if cx.proposing() { Settle::Lock } else { Settle::Plan };
        settle(cx, root, *domain, how).await
    }
}

/// The lock of one domain as the audit reads it, keyed by the root and the index of the domain. The audit judges each
/// record itself, so a lock with matching inputs replays, also with a record that a policy forbids. Else it settles as
/// [`Replayed`] does.
#[derive(Debug)]
pub struct Audited;

impl Query for Audited {
    const NAME: &'static str = "Audited";
    type Key = (Root, usize);
    type Value = Lock;

    async fn compute(cx: &mut Cx<'_>, (root, domain): &(Root, usize)) -> Result<Lock, Failure> {
        settle(cx, root, *domain, Settle::Audit).await
    }
}

/// The lock that a resolve of one domain would write, keyed by the root and the index of the domain.
/// It writes nothing, and reads `Drift`, so each run drafts again and no run keeps a lock that is not
/// written. Its [`Resolved`] names each changed input and each move, or that the lock replays.
#[derive(Debug)]
pub struct Drafted;

impl Query for Drafted {
    const NAME: &'static str = "Drafted";
    type Key = (Root, usize);
    type Value = Lock;

    async fn compute(cx: &mut Cx<'_>, (root, domain): &(Root, usize)) -> Result<Lock, Failure> {
        let outline = cx.get::<project::Load>(root).await?;
        cx.get::<Drift>(&root.native().join(file(*domain, &outline.domains[*domain].name)))
            .await?;
        settle(cx, root, *domain, Settle::Draft).await
    }
}

/// What `sr update` relaxes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    /// Relax only the named tool solution.
    pub tool: bool,
    /// The names of the packages whose versions move. Each package moves when it is empty.
    pub names: Vec<String>,
    /// `--precise`: a version of the one named package, or the revision of its git source.
    pub precise: Option<Precise>,
}

impl Update {
    /// A tool selection matches only the tool declaration.
    pub(crate) fn holds(&self, lock: &Lock, name: &str) -> bool {
        if self.tool {
            lock.tools.iter().any(|tool| tool.name == name)
        } else {
            holds(lock, name)
        }
    }

    /// An update with no names applies to every domain.
    pub(crate) fn touches(&self, lock: &Lock) -> bool {
        self.names.is_empty() || self.names.iter().any(|name| self.holds(lock, name))
    }
}

/// What `sr update --precise` pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Precise {
    /// A version, the one version of its bucket.
    Version(Version),
    /// The smallest published fix that the project permits.
    Advisory(Arc<crate::source::advisory::Advisory>),
    /// The revision of the git source of the package, where a branch, a tag, or a name under `refs/` names it.
    Revision(Revision),
}

/// A pin encodes as its text: a version, or a revision with its object format, which no version can be.
impl Persist for Precise {
    fn encode(&self, e: &mut Writer<'_, impl crate::digest::Sink>) {
        match self {
            Self::Version(version) => version.encode(e),
            Self::Revision(revision) => e.display(revision),
            Self::Advisory(issue) => {
                e.str("advisory");
                issue.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let text = d.str()?;
        d.allocation(text.len())?;
        if text == "advisory" {
            return Some(Self::Advisory(Arc::new(crate::source::advisory::Advisory::decode(d)?)));
        }
        Some(match Revision::parse(text) {
            Some(revision) => Self::Revision(revision),
            None => Self::Version(Version::parse(text).ok()?),
        })
    }
}

/// The lock of one domain after `sr update`, keyed by the root, the index of the domain, and what
/// the update relaxes. It reads `Drift`, so each run resolves again.
#[derive(Debug)]
pub struct Updated;

impl Query for Updated {
    const NAME: &'static str = "Updated";
    type Key = (Root, usize, Update);
    type Value = Lock;

    async fn compute(cx: &mut Cx<'_>, (root, domain, update): &(Root, usize, Update)) -> Result<Lock, Failure> {
        let outline = cx.get::<project::Load>(root).await?;
        cx.get::<Drift>(&root.native().join(file(*domain, &outline.domains[*domain].name)))
            .await?;
        // A revision moves the whole Git source. A draft identifies that source even for a new transitive dependency.
        let sources = if matches!(update.precise, Some(Precise::Revision(_))) {
            Some(Read::One(settle(cx, root, *domain, Settle::Sources).await?))
        } else {
            None
        };
        settle(cx, root, *domain, Settle::Update(update, sources.as_ref())).await
    }
}

persist!(Update { tool, names, precise });

/// The dependencies that one `sr add` adds with no requirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addition {
    /// The directory of the member, relative to the root.
    pub member: PathBuf,
    /// Their table: `deps`, `test-deps`, or `build-deps`.
    pub table: String,
    /// The packages.
    pub names: Vec<String>,
    /// The registry, by name.
    pub registry: String,
    /// The features that each entry requests.
    pub features: Vec<String>,
    /// Whether each entry requests the default features.
    pub default_features: bool,
}

/// The version that `sr add` writes for each package of an [`Addition`], in its order, keyed by the root, the index of
/// the domain, and the addition. One draft holds the requirement `*` of each package, so the versions solve together
/// and with each other requirement. The policy of the domain admits each version. The solver decides each package
/// first, with its bucket, in the order of the addition, at its newest version. A locked version moves where that
/// version needs it. Where that adds a second bucket of a package of the addition, the draft solves again with each
/// choice of a bucket last, so it takes a bucket that the solution holds. Where the member states a `rust-version`,
/// each version is that of its `msrv` solution. The draft writes nothing, and reads `Drift`, so each run drafts again.
/// `None` for a package that is in no record.
#[derive(Debug)]
pub struct Added;

impl Query for Added {
    const NAME: &'static str = "Added";
    type Key = (Root, usize, Addition);
    type Value = Vec<Option<Version>>;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, domain, addition): &(Root, usize, Addition),
    ) -> Result<Vec<Option<Version>>, Failure> {
        let outline = cx.get::<project::Load>(root).await?;
        cx.get::<Drift>(&root.native().join(file(*domain, &outline.domains[*domain].name)))
            .await?;
        let lock = settle(cx, root, *domain, Settle::Add(addition)).await?;
        let request = cx.get::<Request>(&(root.clone(), *domain)).await?;
        let bound = (request.roots.iter())
            .find(|member| member.dir == addition.member)
            .and_then(|member| member.rust_version.as_ref());
        let msrv = bound.and_then(|bound| {
            let name = format!("msrv {bound}");
            (lock.solutions.iter()).find_map(|(solution, records)| (*solution == name).then_some(records))
        });
        let taken = |records: &[Package], added: &str| {
            (records.iter())
                .filter(|package| {
                    identity_of(&package.identity).is_some_and(|(name, _, source)| {
                        name == added && matches!(source, Source::Registry(registry) if *registry == *addition.registry)
                    })
                })
                .map(|package| package.version.clone())
                .max()
        };
        Ok((addition.names.iter())
            .map(|name| {
                msrv.and_then(|records| taken(records, name))
                    .or_else(|| taken(&lock.packages, name))
            })
            .collect())
    }
}

persist!(Addition {
    member,
    table,
    names,
    registry,
    features,
    default_features
});

/// `request` with the requirement `*` of each package of `addition`. SR1009 for a member that the domain does not hold.
fn added(cx: &Cx<'_>, request: &ResolveRequest, addition: &Addition) -> Result<ResolveRequest, Failure> {
    let member = (request.roots.iter()).position(|member| member.dir == addition.member);
    let Some(member) = member.and_then(|member| u32::try_from(member).ok()) else {
        let message = format!("`{}` is no member of the domain", addition.member.display());
        return Err(vec![Diagnostic::error("SR1009", message)]);
    };
    let class = match addition.table.as_str() {
        "test-deps" => DepClass::Test,
        "build-deps" => DepClass::Build,
        _ => DepClass::Normal,
    };
    let spec = project::DepSpec {
        features: addition
            .features
            .iter()
            .map(|feature| cx.intern(feature))
            .collect::<Result<_, _>>()?,
        default_features: addition.default_features,
        ..project::DepSpec::default()
    };
    let mut request = request.clone();
    for name in &addition.names {
        let path = format!("{}.{name}", addition.table);
        let name = cx.intern(name)?;
        let target = Target::External(Box::new(project::Requirement {
            name,
            version: Some(VersionReq::STAR),
            source: Source::Registry(addition.registry.as_str().into()),
            shared: false,
            features: Vec::new(),
            default_features: None,
        }));
        request.requirements.push(super::Requirement {
            id: Key {
                manifest: project::display(&addition.member, crate::MANIFEST),
                path: path.clone(),
            },
            entry: path,
            member,
            dep: Dep {
                name,
                class,
                krate: None,
                target,
                spec: Some(Box::new(spec.clone())),
            },
            targets: None,
        });
    }
    super::request::order(&mut request.requirements);
    Ok(request)
}

/// Whether `solution` holds more than one version of a package of `addition`.
fn doubles(solution: &Solution, addition: &Addition, names: &Names) -> bool {
    let names = names.read();
    (solution
        .records()
        .chunk_by(|a, b| a.candidate().name == b.candidate().name))
    .any(|run| {
        let name = names.text(run[0].candidate().name);
        run.len() > 1 && addition.names.iter().any(|added| added == name)
    })
}

/// Whether `lock` holds a record of the package `name`.
#[must_use]
pub fn holds(lock: &Lock, name: &str) -> bool {
    lock.records().any(|record| lock::name_of(&record.identity) == name)
        || lock.tools.iter().any(|tool| tool.name == name)
}

/// The lowest version that a solution of `lock` binds to the record `identity` of its `default` solution:
/// the version of that record, and of the record of the same identity in the `msrv` solution of
/// `rust_version`, where the package states one. `None` when `default` holds no such record.
#[must_use]
pub fn lowest<'l>(lock: &'l Lock, identity: &str, rust_version: Option<&str>) -> Option<&'l Version> {
    let default = &lock.packages.iter().find(|record| record.identity == identity)?.version;
    let msrv = rust_version.and_then(super::release).and_then(|bound| {
        let name = format!("msrv {bound}");
        let (_, records) = lock.solutions.iter().find(|(held, _)| *held == name)?;
        records.iter().find(|record| record.identity == identity)
    });
    Some(msrv.map_or(default, |record| (&record.version).min(default)))
}

fn holds_one(package: &Package, names: &[String]) -> bool {
    identity_of(&package.identity).is_some_and(|(name, ..)| names.contains(&name))
}

/// What a settle of a lock is for.
#[derive(Clone, Copy)]
enum Settle<'u> {
    /// The lock of a domain: `sr lock`, and each reader of [`Locked`].
    Lock,
    /// The lock that a plan reads ([`Replayed`]).
    Plan,
    /// Another selection for this plan. The original diagnostic gives the path if no selection works.
    Reconsider(&'u Arc<[super::Cycle]>, &'u Failure, &'u Lock),
    /// The lock that the audit reads ([`Audited`]).
    Audit,
    /// `sr why lock`, which writes nothing.
    Draft,
    /// The Git sources of a revision update. This resolve writes and reports nothing.
    Sources,
    /// `sr update` with the current sources for a Git revision.
    Update(&'u Update, Option<&'u Read>),
    /// The draft of `sr add`: a draft with the requirements of an addition, whose packages it relaxes.
    Add(&'u Addition),
    /// The lock that a plan reads, with the toolchain record of this `rust-version` ([`Minimum`]).
    Minimum(&'u Version),
    /// The lock that a plan reads, with the toolchain record of the `nightly` role ([`Nightly`]).
    Nightly,
}

/// The lock for `domain` of the project at `root`. Cargo sends no request for a complete `Cargo.lock`. So the index
/// files that this machine holds answer first, and any other result comes from current files.
async fn settle(cx: &mut Cx<'_>, root: &Root, domain: usize, how: Settle<'_>) -> Result<Lock, Failure> {
    let answered = matches!(how, Settle::Lock | Settle::Plan).then(Arc::<AtomicBool>::default);
    match settled(cx, root, domain, how, answered.clone()).await {
        Err(_) if answered.is_some_and(|answered| answered.load(Relaxed)) => settled(cx, root, domain, how, None).await,
        settled => settled,
    }
}

/// The lock of [`settle`]. An update can replay only an unaffected domain.
/// For a `Cargo.lock` translation, a stored index file sets `answered` when it answers.
/// A lock that moves a version then gives an empty failure.
async fn settled(
    cx: &mut Cx<'_>,
    root: &Root,
    domain: usize,
    how: Settle<'_>,
    answered: Option<Arc<AtomicBool>>,
) -> Result<Lock, Failure> {
    let relaxed = match how {
        Settle::Add(addition) => Some(Update {
            tool: false,
            names: addition.names.clone(),
            precise: None,
        }),
        _ => None,
    };
    let (update, draft) = match how {
        Settle::Lock
        | Settle::Plan
        | Settle::Reconsider(..)
        | Settle::Audit
        | Settle::Minimum(_)
        | Settle::Nightly
        | Settle::Sources => (None, false),
        Settle::Draft => (None, true),
        Settle::Update(update, _) => (Some(update), false),
        Settle::Add(_) => (relaxed.as_ref(), true),
    };
    let outline = cx.get::<project::Load>(root).await?;
    let members = outline.members(domain);
    let file = file(domain, &outline.domains[domain].name);
    let path = root.native().join(&file);
    let requested = cx.get::<Request>(&(root.clone(), domain)).await?;
    let request: Cow<'_, ResolveRequest> = match how {
        Settle::Add(addition) => Cow::Owned(added(cx, &requested, addition)?),
        _ => Cow::Borrowed(&requested),
    };
    // A lock carries the selected versions. A local proof also depends on each active solver constraint.
    let logs = cx.lent::<Origins>().is_some_and(|origins| !origins.logs.is_empty());
    let policy = if !logs
        && request.patches.is_empty()
        && request.policy.denied.is_empty()
        && request.policy.features.is_empty()
    {
        None
    } else {
        let now = cx.lent::<Report>().map_or_else(instant, |report| report.now);
        let expiries = request
            .policy
            .denied
            .iter()
            .map(|r| r.after)
            .chain(request.policy.features.iter().map(|(_, after)| *after));
        let mut key = Encoder::new(Domain::Fingerprint);
        key.digest(&cx.fingerprint::<Request>(&(root.clone(), domain)).await?);
        // An excluded path version can become eligible without an edit to the requirement.
        for patch in &request.patches {
            if let Source::Path(dir) = &patch.source
                && request.patch_member(patch).is_none()
            {
                let manifest = root.dir.join(dir).join("Cargo.toml");
                key.digest(&cx.fingerprint::<crate::engine::inputs::FileDigest>(&manifest).await?);
            }
        }
        if let Some(origins) = cx.lent::<Origins>() {
            for (registry, log) in &origins.logs {
                key.str("signed package identity");
                key.str(registry);
                key.str(&log.policy());
            }
        }
        let mut timed = false;
        for expiry in expiries {
            key.bool(now >= expiry);
            timed |= expiry > now;
        }
        if timed {
            cx.get::<Drift>(&path).await?;
        }
        Some(key.finish())
    };
    let (mut read, seen) = read_bound(cx, &path, &file, &request).await?;
    if let Settle::Reconsider(_, _, old) = how {
        let prior = cx
            .lent::<PlanLocks>()
            .and_then(|locks| locks.pending.get(&file).map(|change| change.seen));
        let unchanged = match prior {
            Some(base) => base == seen,
            None if cx.lent::<UpdateEdits>().is_some() => true,
            None => matches!(&read, Some(Read::One(lock)) if lock == old),
        };
        if !unchanged {
            return Err(vec![unwritten(
                &file,
                &io::Error::other("the lock changed during planning"),
            )]);
        }
    }
    let order = order(cx, root, (&outline, domain), &request).await?;
    let mut inputs = inputs(&request, &cx.names().read(), &order);
    let mut tools = Vec::new();
    if domain == 0 {
        let declared = cx.get::<project::ProjectTools>(root).await?;
        let names = cx.names().read();
        tools.extend(
            declared
                .iter()
                .map(|(spec, library, bin)| tools::Declaration::new(spec, *library, *bin, &names)),
        );
        tools.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    }
    let reached = reach(cx, root, &outline).await?;
    let held = match &read {
        Some(Read::One(lock)) => Some(lock),
        _ => None,
    };
    let locked = cx.lent::<Report>().and_then(|report| report.locked);
    let tools_changed = held.is_some_and(|lock| {
        tools.len() != lock.tools.len()
            || tools
                .iter()
                .zip(&lock.tools)
                .any(|(decl, tool)| decl.selected(tool, &lock.packages, &outline).is_none())
    });
    if locked.is_some() && tools_changed && root.trial.is_none() {
        return Err(vec![
            Diagnostic::error("SR6008", format!("`{file}` does not match `[tools]`"))
                .help("review the root tool declarations and run `sr lock`"),
        ]);
    }
    inputs.bindings = reached.inputs((domain, &request), held, &cx.names().read());
    let release = lock_toolchain(
        cx,
        (root, &file),
        (&outline, domain),
        (&request, &reached),
        (how, update),
        read.as_ref(),
        &mut inputs,
    )
    .await?;
    // A lock with no compiler record does not hold the release that bounds it.
    let bound_by = release.as_ref().filter(|_| inputs.build.is_none()).cloned();
    // git can merge two locks cleanly into records that no resolve chose together. So only a lock whose bytes this
    // store checked replays, and a plan checks what it reads instead.
    let (current, proof) = match &read {
        Some(Read::One(lock))
            if (update.is_none() || matches!(how, Settle::Update(change, _) if !change.touches(lock)))
                && lock.build == inputs.build
                && same_inputs(lock, &inputs)
                && !tools_changed =>
        {
            path_inputs(cx, root, Some(&members), lock, policy).await?
        }
        _ => (false, None),
    };
    let store = cx.store().map(|store| crate::store::Store::new(store.to_path_buf()));
    let planned = matches!(how, Settle::Plan | Settle::Minimum(_) | Settle::Nightly);
    let mut forbidden = Vec::new();
    if current
        && !matches!(how, Settle::Reconsider(..))
        && let Some(Read::One(lock)) = &mut read
    {
        let checked = matches!(how, Settle::Audit)
            || (store.as_ref().zip(seen))
                .is_some_and(|(store, seen)| store.checked(&proof_key(seen, (proof, bound_by.as_ref()))));
        if planned && !checked {
            let now = cx.lent::<Report>().map_or_else(instant, |report| report.now);
            forbidden = self::forbidden(&file, lock, &request, cx.names(), now).map_err(resource)?;
        }
        if checked || (proof.is_none() && planned && forbidden.is_empty()) {
            replays(cx, draft, &file, lock);
            return Ok(std::mem::take(lock));
        }
    }
    let changed = match update {
        None => changed(&file, read.as_ref(), &inputs),
        Some(_) => Vec::new(),
    };
    // In a trial, `--locked` has the meaning of Cargo (owner, 2026-12-02): the trial completes its own lock, and only a
    // move of a record of `Cargo.lock` needs a change.
    if let Some(option) = locked.filter(|_| !current && root.trial.is_none()) {
        return Err(vec![stale((&file, option), read.as_ref(), &inputs)]);
    }
    if locked.is_some() && !forbidden.is_empty() {
        return Err(vec![unsolved(&file, forbidden)]);
    }
    let runtime = cx.runtime();
    let default = bounded(&request, release.as_ref());
    let application = update.filter(|change| !change.tool);
    let (mut metadata, now) = service(cx, root, &members, &outline.settings.registries);
    if matches!(how, Settle::Reconsider(..))
        && let Some(locks) = cx.lent::<PlanLocks>()
    {
        locks.reads.reuse(domain, &mut metadata);
    }
    metadata.trusts = answered.filter(|_| matches!(&read, Some(Read::One(cargo)) if translated(cargo)));
    let offline = cx.lent::<Origins>().is_some_and(|origins| origins.net.offline());
    // A named tool update leaves all other preferences in force. Only the same selection can use this proof.
    let selected = match how {
        Settle::Update(change, None)
            if change.tool
                && offline
                && !current
                && !tools_changed
                && !tools.is_empty()
                && request.registries.is_empty() =>
        {
            Some(change.names.as_slice())
        }
        _ => None,
    };
    let cargo = matches!(how, Settle::Lock | Settle::Plan | Settle::Audit) && tools.is_empty();
    let completion = if (cargo || selected.is_some())
        && outline.domains.len() == 1
        && request.patches.is_empty()
        && request.policy.allow.is_empty()
        && policy.is_none()
        && let (Some(Read::One(old)), Some(seen)) = (&read, seen)
        && translated(old) == cargo
        && (cargo || old.build == inputs.build && same_inputs(old, &inputs))
    {
        let problem = cx.fingerprint::<Request>(&(root.clone(), domain)).await?;
        cx.lent::<Origins>()
            .and_then(|origins| Completion::of((seen, problem), (&inputs, &default), origins, now, selected))
    } else {
        None
    };
    let mut reuse = None;
    if let Some(completion) = &completion {
        metadata.indexes_read = Some(Default::default());
        if let (Some(seen), Some(store), Some(Read::One(lock)), Some(names)) =
            (completion.application, &store, &mut read, selected)
        {
            let (store, completion) = (store.clone(), *completion);
            let proof = proof_key(seen, (None, bound_by.as_ref()));
            if runtime
                .blocking(0, move || store.checked(&proof) && completion.verified(&store))
                .await
            {
                metadata.indexes_read = None;
                // Only the selected tools need their previous packages for preferences and checksum checks.
                let mut kept = std::mem::take(lock);
                lock.tools = kept.tools.extract_if(.., |tool| names.contains(&tool.name)).collect();
                reuse = Some(kept);
            }
        }
    }
    let previous = match how {
        Settle::Update(_, Some(sources)) => Some(sources),
        _ => read.as_ref(),
    };
    let mut prefer = preferences(previous, cx.names(), application, Some(&default)).map_err(resource)?;
    if let Settle::Reconsider(cycles, ..) = how {
        prefer.cycles = Arc::clone(cycles);
    }
    prefer.choose_first(matches!(how, Settle::Add(_)) || prefer.repair.is_some());
    let lowest = cx.lent::<Origins>().map(|origins| origins.lowest.clone());
    for (registry, name) in lowest.unwrap_or_default() {
        prefer.lowest(Source::Registry(registry.into()), cx.intern(&name)?);
    }
    let mut prefer = Arc::new(prefer);
    let mut solving = None;
    if let Some(completion) = &completion
        && matches!(how, Settle::Plan | Settle::Audit)
        && locked.is_some()
        && root.trial.is_some()
        && offline
        && let Some(store) = &store
    {
        let saved = || {
            let (completion, store, release) = (*completion, store.clone(), bound_by.clone());
            runtime.blocking(0, move || completion.read(&store, release.as_ref()))
        };
        let mut answer = saved().await;
        if answer.is_none() {
            solving = completion.claim(runtime, store).await;
            answer = saved().await;
        }
        if let Some((lock, warnings)) = answer {
            let lock = bound(lock, &request, &cx.names().read());
            let (mut moves, _) = moves_of(read.as_ref(), &lock);
            if lock.build == inputs.build && same_inputs(&lock, &inputs) && moves.iter().all(|moved| moved.to.is_none())
            {
                causes(cx, &mut metadata, (&default, &prefer, now), &mut moves).await?;
                write(
                    cx,
                    &mut metadata,
                    (root, path, &file),
                    (&lock, &request, seen),
                    (Some(store), (policy, bound_by.as_ref()), None),
                )
                .await?;
                if let Some(report) = cx.lent::<Report>() {
                    report.resolved.push(Resolved {
                        file,
                        moves,
                        warnings,
                        stats: Stats::default(),
                        changed,
                        patches: Vec::new(),
                    });
                }
                return Ok(lock);
            }
        }
    }
    let (mut new, solution, mut warnings, mut stats, mut entering) = if let Some(lock) = reuse {
        (lock, None, Vec::new(), Stats::default(), Vec::new())
    } else {
        let (solution, warnings, stats) =
            solve_default(cx, &mut metadata, (root, &file), &default, &mut prefer, how, now).await?;
        let new = solved(inputs, &default, &solution, &cx.names().read(), &prefer);
        checksums(cx, read.as_ref(), &file, &new.packages)?;
        let moving = cx.lent::<Report>().and_then(|report| report.update.clone());
        delisted(
            (&prefer, moving.as_deref()),
            (&file, offline),
            &solution,
            &cx.names().read(),
        )?;
        let entering = self::entering(&solution);
        (new, Some(solution), warnings, stats, entering)
    };
    for declaration in tools {
        let change = update.filter(|change| !change.tool || change.names.contains(&declaration.name));
        if solution.is_none() && change.is_none() {
            continue;
        }
        let tool_request = declaration.request(cx.intern("<tool>")?, &default, &new.packages)?;
        let (tool, more, said, entries) = tools::solve_tool(
            cx,
            &mut metadata,
            (root, &file, &mut new),
            &tool_request,
            &declaration,
            previous,
            (change, now),
        )
        .await?;
        new.tools.push(tool);
        stats += more;
        warnings.extend(said);
        entering.extend(entries);
    }
    let (more, said) = if solution.is_some() {
        new.bindings.clear();
        new.binds.clear();
        proofs(
            cx,
            &mut metadata,
            (root, &outline, domain),
            (&request, &file),
            (&reached, previous),
            (application, now),
            (&mut new, &mut entering),
        )
        .await?
    } else {
        new.tools.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        (Stats::default(), Vec::new())
    };
    if metadata.trusts.as_ref().is_some_and(|answered| answered.load(Relaxed))
        && moves_of(read.as_ref(), &new).0.iter().any(|moved| moved.to.is_some())
    {
        return Err(Vec::new());
    }
    if let Some(solution) = &solution {
        new.patch_use.sort_by(|a, b| a.0.cmp(&b.0));
        new.patch_use.dedup_by(|a, b| a.0 == b.0);
        check_patches(
            (&outline, domain, &reached),
            (&default, solution),
            &mut new,
            &cx.names().read(),
        )?;
    }
    // The lock of another domain can hold the buckets of an entry, so `unmatched` then reads all of them.
    if outline.domains.len() == 1 {
        let gone = gone(&outline.settings, std::iter::once(&new));
        if gone.iter().any(|entry| entry.severity == Severity::Error) {
            return Err(gone);
        }
        warnings.extend(gone);
    }
    precise_update(update.filter(|change| change.touches(&new)), &file, &new)?;
    stats += more;
    warnings.extend(said);
    let proved = metadata.prove(runtime, entering);
    if let Err(error) = metadata.beside(runtime, proved).await {
        metadata.end(runtime, solution).await;
        return Err(vec![error]);
    }
    (stats.guesses, stats.wasted) = (metadata.guesses, metadata.wasted());
    // A resolve that gives back the read lock proves that its records solve together.
    if current && let Some(Read::One(lock)) = &mut read {
        if same_records(lock, &new) {
            if let (Some(store), Some(seen)) = (&store, seen) {
                store.check(&proof_key(seen, (proof, bound_by.as_ref())));
            }
            metadata.end(runtime, solution).await;
            replays(cx, draft, &file, lock);
            return Ok(std::mem::take(lock));
        }
        if locked.is_some()
            && let Some(answer) = &solution
        {
            let error = broken(&file, lock, (&new, answer), &cx.names().read());
            metadata.end(runtime, solution).await;
            return Err(vec![error]);
        }
    }
    // The other domain of a trial is the package of cargo-fuzz beside the workspace. Cargo does not read that package here,
    // so its `Cargo.lock` can be old or absent.
    if let Some(option) = locked
        && root.trial.is_some()
        && domain == 0
        && let Some(error) = cargo_locked(moves_of(read.as_ref(), &new).0, option)
    {
        metadata.end(runtime, solution).await;
        return Err(vec![error]);
    }
    if matches!(how, Settle::Sources) {
        metadata.end(runtime, solution).await;
        return Ok(new);
    }
    if !draft {
        let completed = completion
            .filter(|_| {
                warnings
                    .iter()
                    .all(|warning| cargo && warning.code == "SR6004" && warning.source.is_none())
                    && (!cargo || moves_of(read.as_ref(), &new).0.iter().all(|moved| moved.to.is_none()))
                    && metadata.stable_age(request.policy.min_publish_age, now.div_euclid(3600))
            })
            .zip(metadata.indexes_read.take())
            .map(|(completion, indexes)| (completion, indexes, warnings.clone()));
        write(
            cx,
            &mut metadata,
            (root, path, &file),
            (&new, &request, seen),
            (store.as_ref(), (policy, bound_by.as_ref()), completed),
        )
        .await?;
    }
    drop(solving);
    let moved = (&default, &prefer, now);
    report(
        cx,
        &mut metadata,
        (read.as_ref(), &new, solution.as_ref()),
        moved,
        (file, warnings, stats, changed),
    )
    .await?;
    if let Some(locks) = cx.lent::<PlanLocks>() {
        locks.reads.keep(domain, &mut metadata);
    } else if outline.domains[domain].root.is_none()
        && let Some(reads) = cx.lent::<crate::source::ImportReads>()
    {
        reads.keep(domain, &mut metadata);
    }
    metadata.end(runtime, solution).await;
    Ok(new)
}

/// Reads the lock and binds both sides of a merge to the current request.
async fn read_bound(
    cx: &mut Cx<'_>,
    path: &Path,
    file: &str,
    request: &ResolveRequest,
) -> Result<(Option<Read>, Option<B3>), Failure> {
    let Some(bytes) = read_lock(cx, path).await? else {
        return Ok((None, None));
    };
    let read = lock::read(&bytes).map_err(|error| vec![unreadable(file, &bytes, &error)])?;
    let names = cx.names().read();
    let bound = |lock| bound(lock, request, &names);
    let read = match read {
        Read::One(lock) => Read::One(bound(lock)),
        Read::Merge(ours, theirs) => Read::Merge(bound(ours), bound(theirs)),
    };
    Ok((Some(read), Some(B3::of(&bytes))))
}

/// Sets the toolchain records and selects the compiler bound for the default solution.
async fn lock_toolchain(
    cx: &mut Cx<'_>,
    (root, file): (&Root, &str),
    (outline, domain): (&project::Outline, usize),
    (request, reached): (&ResolveRequest, &Reach),
    (how, update): (Settle<'_>, Option<&Update>),
    read: Option<&Read>,
    inputs: &mut Lock,
) -> Result<Option<Version>, Failure> {
    let selected = cx.get::<project::Selected>(root).await?;
    let own = outline.own(domain);
    let named = cx.get::<project::NamedCompiler>(&(root.clone(), own)).await?;
    let selection = (*named).as_ref().unwrap_or(&selected);
    if domain == 0 {
        let sides = sides(read);
        for (bound, _) in &reached.bounds {
            let role = Role::Minimum(bound);
            let acquire = matches!(how, Settle::Minimum(wanted) if wanted == bound);
            let record = role.record(cx, (root, file), &sides, acquire).await?;
            inputs.msrv.extend(record);
        }
        let nightly = project::nightly(outline.settings.toolchain.as_ref()).map(Role::Nightly);
        inputs.nightly = match nightly {
            Some(role) => {
                role.record(cx, (root, file), &sides, matches!(how, Settle::Nightly))
                    .await?
            }
            None => None,
        }
        .map(Box::new);
        if let Some(Role::Nightly(input)) = nightly
            && update.is_some_and(|update| update.names.is_empty())
            && let Some(held) = inputs.nightly.take()
        {
            inputs.nightly = updated(cx, (input, Some(*held))).await?.map(Box::new);
        }
    }
    // The manifest pins a custom toolchain, so the lock holds no record of it, and an update moves none.
    if (domain == 0 || named.is_some()) && selection.custom.is_none() {
        inputs.build = selection.pin.clone().map(Box::new);
        if update.is_some_and(|update| update.names.is_empty()) {
            let channel = selection.channel.as_deref().unwrap_or("stable");
            inputs.build = updated(cx, (channel, selection.pin.clone())).await?.map(Box::new);
        }
    }
    let compiler = if selection.release().is_none() && crate::toolchain::has_local(cx, selection).await? {
        Some(cx.get::<crate::toolchain::Find>(selection).await?)
    } else {
        None
    };
    let release = (inputs.build.as_deref().map(|pin| &pin.release))
        .or_else(|| selection.release())
        .or_else(|| compiler.as_ref().map(|compiler| &compiler.release));
    if domain == 0 {
        let highest = (request.roots.iter())
            .filter_map(|member| member.rust_version.as_ref())
            .max();
        if let (None, Some(release), Some(bound)) = (&selection.channel, release, highest)
            && bound > release
        {
            let message = format!("`rust-version` {bound} needs a newer release than stable {}", release);
            return Err(vec![
                Diagnostic::error("SR2001", message).help("lower `rust-version`, or set `[toolchain] channel`"),
            ]);
        }
    }
    Ok(release.map(|v| Version::new(v.major, v.minor, v.patch)))
}

/// Solves the default request and explains conflicts before the lock changes.
async fn solve_default<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    (root, file): (&Root, &str),
    request: &ResolveRequest,
    prefer: &mut Arc<Prefer>,
    how: Settle<'_>,
    now: i64,
) -> Result<(Solution, Vec<Diagnostic>, Stats), Failure> {
    let (mut outcome, mut warnings, mut stats) = solve(cx, metadata, request, Arc::clone(prefer), now).await?;
    if let (Settle::Add(addition), Ok(solution)) = (how, &outcome)
        && doubles(solution, addition, cx.names())
    {
        Arc::make_mut(prefer).choose_first(false);
        let (again, said, more) = solve(cx, metadata, request, Arc::clone(prefer), now).await?;
        (outcome, warnings) = (again, said);
        stats += more;
    }
    let solution = match outcome {
        Ok(solution) => solution,
        Err(conflict) => {
            if let Settle::Reconsider(_, errors, _) = how {
                return Err(errors.clone());
            }
            let explanation = explain(cx, metadata, request, Arc::clone(prefer), now, conflict).await?;
            let error = metadata
                .beside(cx.runtime(), conflicted(cx, root, file, explanation))
                .await?;
            return Err(warnings.into_iter().chain([error]).collect());
        }
    };
    Ok((solution, warnings, stats))
}

/// Requires the requested version or revision to occur in the solution.
fn precise_update(update: Option<&Update>, file: &str, lock: &Lock) -> Result<(), Failure> {
    // A pin that no requirement takes changes nothing, so it fails.
    if let Some(Update {
        names,
        tool,
        precise: Some(precise),
    }) = update
    {
        let named = names.join(" ");
        let packages = || {
            lock.packages.iter().filter(|_| !tool).chain(
                lock.tools
                    .iter()
                    .filter(|entry| !tool || names.contains(&entry.name))
                    .flat_map(|entry| &entry.packages),
            )
        };
        let refused = match precise {
            Precise::Version(version) => (!packages().any(|p| holds_one(p, names) && p.version == *version))
                .then(|| format!("the requirements of `{file}` take no `{named} {version}`")),
            Precise::Revision(revision) => (!packages()
                .any(|p| holds_one(p, names) && p.revision.as_deref().and_then(Revision::parse) == Some(*revision)))
            .then(|| {
                format!(
                    "the requirements of `{file}` take no `{named}` at the revision `{}`",
                    revision.hex()
                )
            }),
            Precise::Advisory(issue) => lock
                .records()
                .find(|p| issue.matches_record(p))
                .map(|p| format!("`{file}` still holds `{named} {}`, affected by {}", p.version, issue.id)),
        };
        if let Some(message) = refused {
            return Err(vec![Diagnostic::error("SR6010", message)]);
        }
    }
    Ok(())
}

/// A Cargo translation or a verified application for an offline tool update.
/// The latter reuses the input lock itself, so only the index evidence needs storage.
#[derive(Clone, Copy)]
struct Completion {
    key: B3,
    application: Option<B3>,
}

type Completed = (Completion, BTreeMap<String, B3>, Vec<Diagnostic>);

impl Completion {
    fn of(
        (seen, problem): (B3, B3),
        (inputs, request): (&Lock, &ResolveRequest),
        origins: &Origins,
        now: i64,
        selected: Option<&[String]>,
    ) -> Option<Self> {
        if !origins.staged.is_empty() || selected.is_some() && !origins.lowest.is_empty() {
            return None;
        }
        let mut key = Encoder::new(Domain::Fingerprint);
        if let Some(names) = selected {
            key.str("Verified tool update");
            key.seq(names, |key, name| key.str(name));
        } else {
            key.str("Cargo lock completion v2");
        }
        for (name, index, _) in indexed(origins, &request.registries) {
            let Location::Url(url) = index else { return None };
            key.str(&name);
            key.str(&url);
        }
        key.str(crate::VERSION);
        key.str(crate::REVISION.unwrap_or_default());
        key.digest(&seen);
        key.digest(&problem);
        key.str(&lock::write(inputs));
        key.option(request.policy.toolchain.as_ref(), |key, release| {
            key.str(&release.to_string())
        });
        if (selected.is_some() || !request.requirements.is_empty()) && request.policy.min_publish_age != 0 {
            key.i64(now.div_euclid(3600));
        }
        Some(Self {
            key: key.finish(),
            application: selected.map(|_| seen),
        })
    }

    /// One offline checkout solves. Other checkouts wait once for its result. An absent result permits independent solves.
    async fn claim(self, runtime: &crate::sys::rt::Context, store: &Store) -> Option<crate::sys::fs::Lock> {
        let held = store.clone();
        let take = move || -> io::Result<_> {
            let mut file = held.open_claim(&self.key)?;
            file.take(crate::sys::fs::try_lock)?;
            Ok(file.into_lock())
        };
        match runtime.blocking(0, take).await {
            Ok(lock) => return Some(lock),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            // An unavailable store lock only prevents sharing.
            Err(_) => return None,
        }
        let store = store.clone();
        let claims = crate::sys::rt::Claims::new(1);
        let deadline = crate::sys::rt::sleep(std::time::Duration::from_secs(30));
        // On timeout the checkout uses its own solver. The waiter never holds the lock during that solve.
        drop(
            claims
                .take(runtime, move || store.open_claim(&self.key), deadline)?
                .await,
        );
        None
    }

    fn key(self, indexes: &[u8]) -> String {
        format!("Cargo lock {} {}", self.key, B3::of(indexes))
    }

    fn save(
        self,
        store: &Store,
        indexes: BTreeMap<String, B3>,
        (lock, digest): (&[u8], B3),
        warnings: Vec<Diagnostic>,
    ) {
        let mut writer = Writer::into(Vec::new());
        indexes.into_iter().collect::<Vec<_>>().encode(&mut writer);
        let indexes = writer.finish();
        if let Some(seen) = self.application {
            // A changed lock can give different preferences. Its first update must prove them.
            if digest == seen {
                store.check(&self.proof(&indexes));
                store.write_note(Notes::CargoLock, &format!("Cargo indexes {}", self.key), &indexes);
            }
            return;
        }
        let key = self.key(&indexes);
        let mut diagnostics = Writer::into(Vec::new());
        warnings.encode(&mut diagnostics);
        store.write_note(
            Notes::CargoLock,
            &format!("{key} diagnostics {digest}"),
            &diagnostics.finish(),
        );
        store.write_note(Notes::CargoLock, &key, lock);
        store.write_note(Notes::CargoLock, &format!("Cargo indexes {}", self.key), &indexes);
    }

    fn proof(self, indexes: &[u8]) -> B3 {
        proof_key(self.key, (Some(B3::of(indexes)), None))
    }

    fn verified(self, store: &Store) -> bool {
        self.indexes(store)
            .is_some_and(|indexes| store.checked(&self.proof(&indexes)))
    }

    /// Each registry file must still have the bytes that supplied the solve.
    fn indexes(self, store: &Store) -> Option<Vec<u8>> {
        let indexes = store.note(Notes::CargoLock, &format!("Cargo indexes {}", self.key))?;
        let mut reader = Decoder::new(&indexes);
        for (url, expected) in Vec::<(String, B3)>::decode(&mut reader)? {
            let note = store.note(Notes::Fetch, &url)?;
            if note.first_chunk()? != expected.as_bytes() {
                return None;
            }
        }
        reader.rest().is_empty().then_some(indexes)
    }

    /// The completed lock, whose proof covers `release` too ([`Beside`]).
    fn read(self, store: &Store, release: Option<&Version>) -> Option<(Lock, Vec<Diagnostic>)> {
        let key = self.key(&self.indexes(store)?);
        let bytes = store.note(Notes::CargoLock, &key)?;
        let digest = B3::of(&bytes);
        if !store.checked(&proof_key(digest, (None, release))) {
            return None;
        }
        let diagnostics = store.note(Notes::CargoLock, &format!("{key} diagnostics {digest}"))?;
        let mut reader = Decoder::new(&diagnostics);
        let warnings = Vec::<Diagnostic>::decode(&mut reader)?;
        if !reader.rest().is_empty()
            || warnings.iter().any(|warning| {
                warning.code != "SR6004" || warning.severity != Severity::Warning || warning.source.is_some()
            })
        {
            return None;
        }
        match lock::read(&bytes).ok()? {
            Read::One(lock) => Some((lock, warnings)),
            Read::Merge(..) => None,
        }
    }
}

/// What the proof of a lock covers beside the lock: the digest of its other inputs, and the release that bounds a lock
/// with no compiler record.
type Beside<'a> = (Option<B3>, Option<&'a Version>);

/// A lock that holds all the inputs of its proof needs no extra hash.
fn proof_key(lock: B3, (inputs, release): Beside<'_>) -> B3 {
    if inputs.is_none() && release.is_none() {
        return lock;
    }
    let mut key = Encoder::new(Domain::Fingerprint);
    key.str("supply-chain lock proof");
    key.digest(&lock);
    key.option(inputs.as_ref(), Encoder::digest);
    key.option(release, |key, release| key.str(&release.to_string()));
    key.finish()
}

/// Writes `new` at `path` over the bytes of digest `seen` that the settle read. The store notes the written bytes.
async fn write<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    (root, path, file): (&Root, PathBuf, &str),
    (new, request, seen): (&Lock, &ResolveRequest, Option<B3>),
    (store, (policy, release), completed): (Option<&Store>, Beside<'_>, Option<Completed>),
) -> Result<(), Failure> {
    let runtime = cx.runtime();
    let text = unbound(new, request, &cx.names().read(), &new.options.allow)?;
    let digest = B3::of(text.as_bytes());
    let (_, proof) = path_inputs(cx, root, None, new, policy).await?;
    let note = store.cloned().zip(completed);
    // The proof certifies these bytes and their inputs, even if the caller later declines publication.
    // A later build must resolve again if the preview did not publish this lock.
    if cx.lent::<UpdateEdits>().is_some() {
        cx.get::<Drift>(&path).await?;
    }
    if let Some(edits) = cx.lent::<UpdateEdits>() {
        if let Some(store) = store {
            store.check(&proof_key(digest, (proof, release)));
        }
        if let Some((store, (completion, indexes, warnings))) = note {
            completion.save(&store, indexes, (text.as_bytes(), digest), warnings);
        }
        edits.0.push(Edit {
            path,
            base: seen,
            bytes: Some(text.into_bytes()),
        });
        return Ok(());
    }
    let change = Publication {
        state: cx
            .store()
            .map(|store| store.join("state").join(crate::store::workspace(&root.dir))),
        path,
        seen,
        text,
        digest,
        checked: store.cloned().map(|store| (store, proof_key(digest, (proof, release)))),
        note,
    };
    // A Cargo trial keeps its first solution in its private output even if a later fetch fails.
    if root.trial.is_none() && cx.lent::<PlanLocks>().is_some() {
        // A failed walk leaves the old file in place. The next revision must check it again.
        cx.get::<Drift>(&change.path).await?;
        if let Some(locks) = cx.lent::<PlanLocks>() {
            locks.pending.insert(file.to_owned(), change);
            return Ok(());
        }
    }
    metadata.beside(runtime, change.publish(cx, file)).await
}

/// Lock replacements of an unlocked build. Only an acyclic plan publishes them.
#[derive(Default)]
pub(crate) struct PlanLocks {
    pending: BTreeMap<String, Publication>,
    reads: crate::source::ImportReads,
}

impl PlanLocks {
    /// The build accepts the selected locks after the plan verifies, even when the engine reuses its units.
    pub(crate) async fn publish(
        self,
        runtime: &crate::sys::rt::Context,
        engine: &mut crate::engine::Engine,
    ) -> Result<(), Failure> {
        drop(self.reads);
        for (file, change) in self.pending {
            let path = change.write(runtime, engine.lent_mut(), &file).await?;
            engine.renew::<Written>(runtime, &path).await?;
        }
        Ok(())
    }
}

/// Replace only the rejected domain. Readers of its earlier bindings must walk the new graph.
pub(crate) async fn reconsider(
    cx: &mut Cx<'_>,
    (root, domain, file): (&Root, usize, &str),
    cycles: &Arc<[super::Cycle]>,
    errors: &Failure,
) -> Result<(), Failure> {
    if let Some(edits) = cx.lent::<UpdateEdits>() {
        let path = root.native().join(file);
        edits.0.retain(|edit| edit.path != path);
    }
    let previous = cx.lent::<Report>().and_then(|report| {
        let at = report.resolved.iter().rposition(|record| record.file == file)?;
        Some(report.resolved.remove(at).stats)
    });
    let old = cx.get::<Replayed>(&(root.clone(), domain)).await?;
    let since = cx.mark();
    let new = settled(cx, root, domain, Settle::Reconsider(cycles, errors, &old), None).await?;
    if let Some(more) = previous
        && let Some(last) = cx.lent::<Report>().and_then(|report| report.resolved.last_mut())
        && last.file == file
    {
        last.stats += more;
    }
    cx.replace::<Replayed>(&(root.clone(), domain), new, since).await
}

/// The bytes of one settled lock and the evidence for that exact replacement.
struct Publication {
    state: Option<PathBuf>,
    path: PathBuf,
    seen: Option<B3>,
    text: String,
    digest: B3,
    checked: Option<(Store, B3)>,
    note: Option<(Store, Completed)>,
}

impl Publication {
    async fn publish(self, cx: &mut Cx<'_>, file: &str) -> Result<(), Failure> {
        let path = self.write(cx.runtime(), cx.lent(), file).await?;
        cx.renew::<Written>(&path).await?;
        Ok(())
    }

    async fn write(
        self,
        runtime: &crate::sys::rt::Context,
        round: Option<&mut crate::ops::edit::FixLocks>,
        file: &str,
    ) -> Result<PathBuf, Failure> {
        let Self {
            state,
            path,
            seen,
            text,
            digest,
            checked,
            note,
        } = self;
        // The commit can wait for the lock of the workspace, so it runs on a file worker.
        let intent = round
            .as_deref()
            .map(|round| round.intent(&path, seen, digest))
            .transpose()
            .map_err(|error| vec![unwritten(file, &error)])?
            .flatten();
        let written = runtime.blocking(usize::MAX, move || {
            if let Some((store, (completion, indexes, warnings))) = note {
                completion.save(&store, indexes, (text.as_bytes(), digest), warnings);
            }
            commit(path, seen, text, state.as_deref(), intent)
        });
        let path = written.await.map_err(|error| vec![unwritten(file, &error)])?;
        if let Some(round) = round {
            round.wrote(&path, digest);
        }
        if let Some((store, key)) = checked {
            store.check(&key);
        }
        Ok(path)
    }
}

/// Adds the [`Resolved`] of the settle to the lent [`Report`].
async fn report<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    (read, new, solution): (Option<&Read>, &Lock, Option<&Solution>),
    (default, prefer, now): (&ResolveRequest, &Arc<Prefer>, i64),
    (file, warnings, stats, changed): (String, Vec<Diagnostic>, Stats, Vec<String>),
) -> Result<(), Failure> {
    let moves = if let Some(solution) = solution {
        let (mut moves, translated) = moves_of(read, new);
        held_back(default, (&cx.names().read(), now, prefer), solution, &mut moves);
        if translated {
            causes(cx, metadata, (default, prefer, now), &mut moves).await?;
        }
        moves
    } else {
        Vec::new()
    };
    if let Some(report) = cx.lent::<Report>() {
        report.resolved.push(Resolved {
            file,
            moves,
            warnings,
            stats,
            changed,
            patches: new.patch_use.clone(),
        });
    }
    Ok(())
}

/// Solves each `msrv <bound>` of `reached` that reaches a member of `domain`, beside each other domain whose patched
/// members it reaches. Each solution that holds adds its records to `new`, and its entering versions to `entering`.
/// Gives the statistics of the solves, and the warning of each bound that does not hold.
async fn proofs<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    (root, outline, domain): (&Root, &project::Outline, usize),
    (request, file): (&ResolveRequest, &str),
    (reached, read): (&Reach, Option<&Read>),
    (update, now): (Option<&Update>, i64),
    (new, entering): (&mut Lock, &mut Vec<(Source, Arc<super::LogEntry>)>),
) -> Result<(Stats, Vec<Diagnostic>), Failure> {
    let (mut stats, mut warnings) = (Stats::default(), Vec::new());
    if reached.bounds.is_empty() {
        return Ok((stats, warnings));
    }
    let crossing: Vec<usize> = (0..outline.domains.len())
        .filter(|&other| other != domain && reached.crosses(other))
        .collect();
    for (bound, reaches) in &reached.bounds {
        if !reaches.iter().any(|&(of, _)| of == domain) && crossing.is_empty() {
            continue;
        }
        let mut members = reaches.clone();
        let name = format!("msrv {bound}");
        let prefer = minimum_prefer(read, (&name, &new.packages), cx.names(), update).map_err(resource)?;
        let mut others = Vec::with_capacity(crossing.len());
        for &other in &crossing {
            let file = self::file(other, &outline.domains[other].name);
            let bytes = read_lock(cx, &root.native().join(&file)).await?;
            let held = bytes.as_deref().and_then(|bytes| lock::read(bytes).ok());
            let packages = sides(held.as_ref()).first().map_or(&[][..], |lock| &lock.packages[..]);
            let prefer = minimum_prefer(held.as_ref(), (&name, packages), cx.names(), update).map_err(resource)?;
            others.push((other, cx.get::<Request>(&(root.clone(), other)).await?, prefer));
        }
        // A package of a solution can depend on a member that a root `[patch]` gives. That member joins the bound with
        // each member that it reaches, also in another domain, and each domain solves again, until no member joins.
        let (proved, msrv) = loop {
            let mut joined = Vec::new();
            for (other, request, prefer) in &others {
                let msrv = reached.request((*other, request), bound, &members);
                let (proved, _, more) = solve(cx, metadata, &msrv, Arc::clone(prefer), now).await?;
                stats += more;
                if let Ok(solution) = &proved {
                    joined.extend(reached.joined(*other, solution));
                }
            }
            let msrv = reached.request((domain, request), bound, &members);
            let (proved, _, more) = solve(cx, metadata, &msrv, Arc::clone(&prefer), now).await?;
            stats += more;
            if let Ok(solution) = &proved {
                joined.extend(reached.joined(domain, solution));
            }
            joined.retain(|member| !members.contains(member));
            if joined.is_empty() {
                break (proved, msrv);
            }
            members.extend(joined);
            members.sort_unstable();
            members.dedup();
        };
        let members: Vec<u32> = (members.into_iter())
            .filter_map(|(of, member)| (of == domain).then_some(member))
            .collect();
        if members.is_empty() {
            continue;
        }
        let mut bindings: lock::Bindings = {
            let names = cx.names().read();
            (members.iter())
                .map(|&member| (names.text(request.roots[member as usize].name).to_owned(), Vec::new()))
                .collect()
        };
        bindings.sort();
        match proved {
            Ok(solution) => {
                entering.extend(self::entering(&solution));
                new.patch_use.extend_from_slice(&solution.patches);
                let roots = Lock {
                    members: new.members.clone(),
                    ..Lock::default()
                };
                let proved = solved(roots, &msrv, &solution, &cx.names().read(), &prefer);
                checksums(cx, read, file, &proved.packages)?;
                let records = differences(&new.packages, proved.packages);
                new.solutions.push((name.clone(), records));
                let mut binds = Vec::new();
                for (member, deps) in &mut bindings {
                    if let Some(proved) = proved.members.iter().find(|proved| proved.name == *member) {
                        deps.clone_from(&proved.deps);
                        if !proved.binds.is_empty() {
                            binds.push((member.clone(), proved.binds.clone()));
                        }
                    }
                }
                if !binds.is_empty() {
                    new.binds.push((name.clone(), binds));
                }
            }
            Err(conflict) => {
                let explanation = explain(cx, metadata, &msrv, Arc::clone(&prefer), now, conflict).await?;
                let message =
                    format!("`rust-version` {bound} does not hold: no versions of the dependencies build with it");
                let mut warning = Diagnostic::warning("SR6014", message);
                for line in explanation.lines.iter().filter(|line| !line.is_empty()) {
                    warning = warning.note(line.clone());
                }
                for fix in &explanation.fixes {
                    warning = warning.help(fix.clone());
                }
                warnings.push(warning.note("`default` stays usable"));
            }
        }
        new.bindings.push((name, bindings));
    }
    Ok((stats, warnings))
}

/// The signed entries of the solution. The store recognizes entries it already proved.
fn entering(solution: &Solution) -> Vec<(Source, Arc<super::LogEntry>)> {
    (solution.records().iter())
        .map(super::Record::candidate)
        .filter_map(|candidate| match &candidate.log {
            Logged::Entry(entry) => Some((candidate.source.clone(), Arc::clone(entry))),
            Logged::Unchecked | Logged::Absent | Logged::Staged => None,
        })
        .collect()
}

/// The bindings that the requirements of each member of `request` decide: the one record of its name in `records` that
/// a requirement takes. A root `[patch]` entry can give the package another source or a member, so a requirement on a
/// patched package decides nothing. A lock file lists only the other bindings.
fn decided<'l>(request: &ResolveRequest, records: &'l [Package], names: &Interner) -> Vec<FastSet<&'l str>> {
    let index = Records::of(records);
    let mut decided = vec![FastSet::default(); request.roots.len()];
    for requirement in &request.requirements {
        let Target::External(written) = &requirement.dep.target else {
            continue;
        };
        let name = names.text(written.name);
        if request.patch(names, &written.source, written.name).is_some() {
            continue;
        }
        let mut taken = (index.named(records, name)).filter(|&(at, ..)| takes(written.version.as_ref(), &records[at]));
        if let (Some((at, ..)), None) = (taken.next(), taken.next()) {
            decided[requirement.member as usize].insert(records[at].identity.as_str());
        }
    }
    decided
}

/// An index of the records of a lock, so the records of one package are a run of its order. Each method takes the
/// records that it indexed.
#[derive(Debug)]
struct Records {
    /// The place of each record, sorted by [`by_name`].
    sorted: Vec<u32>,
    /// The bucket and source of each record, by place. `None` for an identity that [`identity_of`] does not read.
    parsed: Vec<Option<(Bucket, Source)>>,
}

impl Records {
    fn of(packages: &[Package]) -> Self {
        let parsed = (packages.iter())
            .map(|package| identity_of(&package.identity).map(|(_, bucket, source)| (bucket, source)))
            .collect();
        Self {
            sorted: sorted(packages, |package| by_name(&package.identity)),
            parsed,
        }
    }

    fn find(&self, packages: &[Package], identity: &str) -> Option<usize> {
        let wanted = by_name(identity);
        let found = (self.sorted).binary_search_by(|&at| by_name(&packages[at as usize].identity).cmp(&wanted));
        found.ok().map(|found| self.sorted[found] as usize)
    }

    /// The place, bucket, and source of each record of the package `name` whose identity [`identity_of`] reads.
    fn named<'r>(&'r self, packages: &'r [Package], name: &str) -> impl Iterator<Item = (usize, Bucket, &'r Source)> {
        let named = |at: &u32| lock::name_of(&packages[*at as usize].identity);
        let run = &self.sorted[self.sorted.partition_point(|at| named(at) < name)..];
        let run = &run[..run.partition_point(|at| named(at) == name)];
        run.iter().filter_map(|&at| {
            let (bucket, source) = self.parsed[at as usize].as_ref()?;
            Some((at as usize, *bucket, source))
        })
    }
}

/// The order of an index of records: by name, then by identity. It is the order of identities when no name holds a byte
/// below a space, as in each lock that subrosa writes.
fn by_name(identity: &str) -> (&str, &str) {
    (lock::name_of(identity), identity)
}

/// The places of `items`, sorted by `key`, with no sort when `items` are in order.
fn sorted<'i, T, K: Ord>(items: &'i [T], key: impl Fn(&'i T) -> K) -> Vec<u32> {
    let mut sorted: Vec<u32> = (0..super::narrow(items.len())).collect();
    if !items.is_sorted_by_key(&key) {
        sorted.sort_unstable_by_key(|&at| key(&items[at as usize]));
    }
    sorted
}

fn roots<'n>(request: &ResolveRequest, names: &'n Interner) -> FastMap<&'n str, usize> {
    (request.roots.iter().enumerate())
        .map(|(at, root)| (names.text(root.name), at))
        .collect()
}

/// Whether `wanted` takes the version of `record`: a SemVer match, or a pinned prerelease where it takes its release.
fn takes(wanted: Option<&VersionReq>, record: &Package) -> bool {
    super::takes(wanted, &record.version, || record.pinned)
}

/// A domain solution as the plan reads it.
#[derive(Debug)]
pub struct Solved {
    lock: Value<Lock>,
    request: Value<ResolveRequest>,
    /// A named solution other than `default`: its records, then each record of `default` that it does
    /// not replace, the bindings of each member that its bound reaches, and the `binds` of each member.
    named: Option<(Vec<Package>, lock::Bindings, lock::Binds)>,
    records: Records,
    /// The place of each member of the lock, sorted by name.
    members: Vec<u32>,
}

/// The dependent of an edge in a [`Solved`]: a member by its name, or a record by its identity.
#[derive(Clone, Copy, Debug)]
pub enum Owner<'o> {
    /// A member, by its package name.
    Member(&'o str),
    /// A record of the lock, by its identity.
    Record(&'o str),
}

/// What an edge binds in a [`Solved`].
#[derive(Debug)]
pub enum Bound<'s> {
    /// The member that a root `[patch]` gives the package of the edge, or whose directory the edge of a path package
    /// names.
    Member,
    /// A record of the lock, with its source.
    Record(&'s Package, Source),
    /// No record: the lock is broken.
    Broken,
}

impl Solved {
    /// The `default` solution of `lock`, the lock of the domain of `request`.
    #[must_use]
    pub fn new(lock: Value<Lock>, request: Value<ResolveRequest>) -> Self {
        let records = Records::of(&lock.packages);
        let members = sorted(&lock.members, |member| member.name.as_str());
        Self {
            lock,
            request,
            named: None,
            records,
            members,
        }
    }

    /// The solution `msrv <bound>` of `lock`, the lock `file` of the domain of `request`. A lock with no
    /// bindings of the solution binds no member in it, because the bound reaches none.
    ///
    /// # Errors
    ///
    /// SR6014 when `lock` binds members in the solution, but holds no solution: its promise does not hold.
    pub fn minimum(
        lock: Value<Lock>,
        request: Value<ResolveRequest>,
        (file, bound): (&str, &Version),
    ) -> Result<Self, Diagnostic> {
        let name = format!("msrv {bound}");
        let bindings = (lock.bindings.iter()).find(|(held, _)| *held == name);
        let own = (lock.solutions.iter()).find(|(held, _)| *held == name);
        let (bindings, own) = match (bindings, own) {
            (Some(_), None) => {
                let message = format!("`rust-version` {bound} does not hold: `{file}` holds no `{name}` solution");
                return Err(Diagnostic::error("SR6014", message)
                    .note("no versions of the dependencies build with it, as `sr lock` reported")
                    .help("raise `rust-version`, or require versions that build with it"));
            }
            (bindings, own) => (
                bindings.map(|(_, bindings)| bindings.clone()).unwrap_or_default(),
                own.map_or(&[][..], |(_, own)| own),
            ),
        };
        let replaced: FastSet<&str> = own.iter().map(|record| record.identity.as_str()).collect();
        let kept = (lock.packages.iter()).filter(|record| !replaced.contains(record.identity.as_str()));
        let packages: Vec<Package> = own.iter().chain(kept).cloned().collect();
        let records = Records::of(&packages);
        let binds = (lock.binds.iter())
            .find(|(held, _)| *held == name)
            .map(|(_, binds)| binds.clone());
        Ok(Self {
            lock,
            request,
            named: Some((packages, bindings, binds.unwrap_or_default())),
            records,
            members: Vec::new(),
        })
    }

    fn packages(&self) -> &[Package] {
        self.named
            .as_ref()
            .map_or(&self.lock.packages, |(packages, ..)| packages)
    }

    /// The `binds` of the member `name`.
    fn binds(&self, name: &str) -> &[lock::Bind] {
        let found = match &self.named {
            Some((.., binds)) => (binds.iter()).find_map(|(member, binds)| (member == name).then_some(binds)),
            None => (self.lock.members.iter()).find_map(|member| (member.name == name).then_some(&member.binds)),
        };
        found.map_or(&[], Vec::as_slice)
    }

    /// The identity of each record that the requirements of the member `name` bind. A named solution has no binding of
    /// a member that its bound does not reach: `None`.
    #[must_use]
    pub fn member(&self, name: &str) -> Option<&[String]> {
        if let Some((_, bindings, _)) = &self.named {
            return (bindings.iter()).find_map(|(member, deps)| (member == name).then_some(&deps[..]));
        }
        let members = &self.lock.members;
        let found = (self.members).binary_search_by(|&at| members[at as usize].name.as_str().cmp(name));
        Some(found.map_or(&[][..], |found| &members[self.members[found] as usize].deps))
    }

    /// The record of `identity`.
    #[must_use]
    pub fn record(&self, identity: &str) -> Option<&Package> {
        let packages = self.packages();
        self.records.find(packages, identity).map(|at| &packages[at])
    }

    /// The record bound by `dep`, an edge of `owner` outside the workspace, as `lock::binding` gives it.
    #[must_use]
    pub fn bind(&self, owner: Owner<'_>, dep: &Dep, names: &Interner) -> Bound<'_> {
        let packages = self.packages();
        let held = match owner {
            Owner::Member(name) => (self.member(name).unwrap_or_default(), self.binds(name), None),
            Owner::Record(identity) => match self.records.find(packages, identity) {
                Some(at) => (
                    &packages[at].deps[..],
                    &packages[at].binds[..],
                    self.records.parsed[at].as_ref().map(|(_, source)| source),
                ),
                None => (&[][..], &[][..], None),
            },
        };
        binding((packages, &self.records), &self.request, held, dep, names)
    }
}

/// The record that `dep`, an edge outside the workspace, binds among `bindings`, the records that its owner binds. It
/// is the record of its requirement in `binds`, else the newest record that matches its name, source after root
/// `[patch]`, and version requirement, as rule 9 of the resolver binds it. A path dependency of a git package, whose
/// source `git` is, takes the git source of its tree, as its record does.
fn binding<'p>(
    (packages, records): (&'p [Package], &Records),
    request: &ResolveRequest,
    (bindings, binds, git): (&[String], &[lock::Bind], Option<&Source>),
    dep: &Dep,
    names: &Interner,
) -> Bound<'p> {
    let Target::External(written) = &dep.target else {
        return Bound::Broken;
    };
    let mapped;
    let written = match git {
        Some(source @ Source::Git { .. }) if matches!(written.source, Source::Path(_)) => {
            mapped = project::Requirement {
                source: source.clone(),
                ..(**written).clone()
            };
            &mapped
        }
        _ => written,
    };
    let name = names.text(written.name);
    // A path package outside the workspace can name the directory of a member.
    if (request.member_at(&written.source)).is_some_and(|member| member.name == written.name) {
        return Bound::Member;
    }
    let patch = request.patch(names, &written.source, written.name);
    if let Some(patch) = patch
        && let Some(member) = request.patch_member(patch)
        && member.name == written.name
        && patch.accepts(written.version.as_ref(), member.version.as_ref())
    {
        return Bound::Member;
    }
    let source = patch
        .filter(|patch| {
            bindings.iter().filter(|id| lock::name_of(id) == name).any(|id| {
                let Some(at) = records.find(packages, id) else {
                    return false;
                };
                records.parsed[at]
                    .as_ref()
                    .is_some_and(|(_, from)| *from == patch.source)
                    && patch.accepts(written.version.as_ref(), Some(&packages[at].version))
            })
        })
        .map_or_else(|| request.indexed(&written.source), |patch| &patch.source);
    let held = |identity: &str| {
        let at = records.find(packages, identity)?;
        let (record, Some((_, from))) = (&packages[at], &records.parsed[at]) else {
            return None;
        };
        (from == source).then_some((record, from))
    };
    let recorded = (binds.iter())
        .filter(|bind| lock::name_of(&bind.record) == name)
        .filter(|bind| bind.version == requirement_text(written.version.as_ref()))
        .find_map(|bind| held(&bind.record));
    let mut bound: Option<(&Package, &Source)> = recorded;
    for identity in bindings
        .iter()
        .filter(|identity| recorded.is_none() && lock::name_of(identity) == name)
    {
        if let Some((record, from)) = held(identity)
            && takes(written.version.as_ref(), record)
            && bound.is_none_or(|(held, _)| record.version > held.version)
        {
            bound = Some((record, from));
        }
    }
    bound.map_or(Bound::Broken, |(record, source)| Bound::Record(record, source.clone()))
}

/// The requirement of an entry as `binds` writes it, `*` for none.
pub(super) fn requirement_text(requirement: Option<&VersionReq>) -> String {
    requirement.map_or_else(|| "*".to_owned(), ToString::to_string)
}

/// `lock` with each binding that a requirement of `request` decides given back to its member.
fn bound(mut lock: Lock, request: &ResolveRequest, names: &Interner) -> Lock {
    let (decided, roots) = (decided(request, &lock.packages, names), roots(request, names));
    for member in &mut lock.members {
        if let Some(&at) = roots.get(member.name.as_str()) {
            member
                .deps
                .extend(decided[at].iter().map(|&identity| identity.to_owned()));
            member.deps.sort();
            member.deps.dedup();
        }
    }
    lock
}

/// Write only the bindings that the reader cannot infer. Reject a missing implied binding with SR9001.
pub(crate) fn unbound(
    lock: &Lock,
    request: &ResolveRequest,
    names: &Interner,
    allow: &[String],
) -> Result<String, Failure> {
    let (decided, roots) = (decided(request, &lock.packages, names), roots(request, names));
    let implied = |name: &str| roots.get(name).map(|&at| &decided[at]);
    for member in &lock.members {
        let Some(decided) = implied(&member.name) else {
            continue;
        };
        if !decided
            .iter()
            .all(|identity| member.deps.iter().any(|dep| dep == identity))
        {
            let message = format!(
                "internal error: a requirement of `{}` decides a record that it does not bind",
                member.name
            );
            return Err(vec![Diagnostic::error("SR9001", message)]);
        }
    }
    Ok(lock::write_with(lock, allow, |member, identity| {
        implied(member).is_none_or(|deps| !deps.contains(identity))
    }))
}

/// Says that the lock `file` replays, when the run is a draft.
fn replays(cx: &mut Cx<'_>, draft: bool, file: &str, lock: &Lock) {
    if draft && let Some(report) = cx.lent::<Report>() {
        report.resolved.push(Resolved {
            file: file.to_owned(),
            moves: Vec::new(),
            warnings: Vec::new(),
            stats: Stats::default(),
            changed: Vec::new(),
            patches: lock.patch_use.clone(),
        });
    }
}

fn same_records(lock: &Lock, new: &Lock) -> bool {
    lock.patch_use == new.patch_use
        && lock.packages == new.packages
        && lock.tools == new.tools
        && lock.solutions == new.solutions
        && lock.bindings == new.bindings
        && lock.binds == new.binds
        && (lock
            .members
            .iter()
            .map(|member| (&member.name, &member.deps, &member.binds)))
        .eq(new
            .members
            .iter()
            .map(|member| (&member.name, &member.deps, &member.binds)))
}

/// SR6016: `--locked` and a lock whose records no resolve chose together, which a clean merge of git can make.
/// Names locked record edges whose locked target versions fail their requirements. If none fail, names
/// each record that resolution moves.
fn broken(file: &str, lock: &Lock, (new, solution): (&Lock, &Solution), names: &Interner) -> Diagnostic {
    let held: Vec<(String, Version)> = (lock.packages.iter())
        .filter_map(|package| Some((identity_of(&package.identity)?.0, package.version.clone())))
        .collect();
    let mut notes = Vec::new();
    for record in solution.records() {
        let candidate = record.candidate();
        let name = names.text(candidate.name);
        if !held
            .iter()
            .any(|(known, version)| known == name && *version == candidate.version)
        {
            continue;
        }
        for dep in &candidate.deps {
            let Target::External(written) = &dep.target else {
                continue;
            };
            let (target, requirement) = (names.text(written.name), written.version.as_ref());
            let versions: Vec<&Version> = (held.iter())
                .filter(|(known, _)| known == target)
                .map(|(_, version)| version)
                .collect();
            if let (Some(requirement), Some(version)) = (requirement, versions.first())
                && !versions.iter().any(|version| requirement.matches(version))
            {
                notes.push(format!(
                    "`{name} {}` requires `{target} {requirement}`, and `{file}` holds `{target} {version}`",
                    candidate.version
                ));
            }
        }
    }
    if notes.is_empty() {
        let version =
            |version: &Option<Version>| version.as_ref().map_or_else(|| "none".to_owned(), ToString::to_string);
        notes = (moves(Some(lock), new).iter())
            .map(|moved| {
                format!(
                    "`{}` moves from {} to {}",
                    moved.identity,
                    version(&moved.from),
                    version(&moved.to)
                )
            })
            .collect();
    }
    unsolved(file, notes)
}

/// SR6016: `--locked` and the lock `file`, whose records do not solve together, as each of `notes` says.
#[must_use]
pub fn unsolved(file: &str, notes: Vec<String>) -> Diagnostic {
    let message = format!("`{file}` holds records that do not solve together, and `--locked` forbids a change");
    let error = Diagnostic::error("SR6016", message);
    (notes.into_iter())
        .fold(error, Diagnostic::note)
        .help("a clean merge of two locks can join records that no resolve chose: run `sr lock`")
}

/// Notes each pair of records of one name in `lock` that the duplicate policy of `request` forbids at `now`, of any two
/// buckets and sources, as in the solver. A git merge can make such a pair.
fn forbidden(file: &str, lock: &Lock, request: &ResolveRequest, names: &Names, now: i64) -> io::Result<Vec<String>> {
    let records = Records::of(&lock.packages);
    let held: Vec<(&str, Bucket, &str)> = (records.sorted.iter())
        .filter_map(|&at| {
            let (bucket, _) = records.parsed[at as usize].as_ref()?;
            let identity = &lock.packages[at as usize].identity;
            Some((lock::name_of(identity), *bucket, identity.as_str()))
        })
        .collect();
    let mut notes = Vec::new();
    for (at, (name, a, first)) in held.iter().enumerate() {
        for (_, b, second) in held[at + 1..].iter().take_while(|(other, ..)| other == name) {
            let symbol = names.intern(name)?;
            if request.forbids(&names.read(), symbol, *a, *b, now) {
                notes.push(format!(
                    "`{file}` holds `{first}` and `{second}`, which the duplicate policy forbids"
                ));
            }
        }
    }
    Ok(notes)
}

/// The request of the `default` solution of `request`: no MSRV bound, and the newest versions that the
/// build toolchain of `release` builds. A toolchain with a prerelease, such as `1.97.0-nightly`, builds what needs
/// `1.97`.
pub(super) fn bounded(request: &ResolveRequest, release: Option<&Version>) -> ResolveRequest {
    let mut default = request.clone();
    default.policy.msrv = None;
    default.policy.toolchain = release.map(|release| Version::new(release.major, release.minor, release.patch));
    default
}

/// The withdrawal status of a locked version and the requested patch candidates.
pub(crate) type Withdrawal = (Option<bool>, Vec<Version>);

/// The current yank status of the linked registry versions. A missing index entry gives no status.
#[derive(Debug)]
pub(crate) struct YankStatus;

impl YankStatus {
    /// The maximum number of registry versions in one query key and one metadata request.
    pub(crate) const BATCH: usize = u64::BITS as usize;
}

/// One locked registry version and whether an advisory needs the available patches.
#[derive(Debug)]
pub(crate) struct YankRequest {
    pub(crate) key: crate::source::Key,
    pub(crate) version: Version,
    pub(crate) patches: bool,
}

impl YankRequest {
    /// Only an ignored advisory needs the other available versions.
    pub(crate) fn read(&self, records: &super::Versions) -> Withdrawal {
        let candidates = records.candidates();
        let status = candidates.iter().find(|c| c.version == self.version).map(|c| c.yanked);
        let available = if self.patches {
            candidates
                .iter()
                .filter(|c| !c.yanked)
                .map(|c| c.version.clone())
                .collect()
        } else {
            Vec::new()
        };
        (status, available)
    }
}

impl Query for YankStatus {
    const NAME: &'static str = "YankStatus";
    type Key = (Root, Vec<(String, String, Version)>, (bool, u64));
    type Value = (Option<B3>, Vec<Withdrawal>);

    async fn compute(
        cx: &mut Cx<'_>,
        (root, selected, (refresh, patches)): &Self::Key,
    ) -> Result<Self::Value, Failure> {
        use super::Index as _;
        let manifest = cx.get::<project::Load>(root).await?;
        // One bit per locked version requests patches for an ignored advisory.
        assert!(selected.len() <= Self::BATCH);
        let selected: Arc<[YankRequest]> = selected
            .iter()
            .enumerate()
            .map(|(i, (registry, name, version))| {
                Ok(YankRequest {
                    key: (Source::Registry(registry.as_str().into()), cx.intern(name)?),
                    version: version.clone(),
                    patches: patches & (1u64 << i) != 0,
                })
            })
            .collect::<Result<_, Failure>>()?;
        let (mut metadata, _) = service(cx, root, &manifest.packages, &manifest.settings.registries);
        let runtime = cx.runtime();
        let mut state = vec![None; selected.len()];
        if !refresh {
            let previous = cx
                .previous::<Self>()
                .await
                .filter(|value| value.1.len() == selected.len());
            let old = previous.as_ref().and_then(|value| value.0);
            let evidence = metadata.reuse_yanks(cx, &selected, old, &mut state).await?;
            if let Some(value) = previous.filter(|_| evidence.is_some() && evidence == old) {
                return Ok(value.as_ref().clone());
            }
            if evidence.is_some() {
                return Ok((evidence, state.into_iter().flatten().collect()));
            }
        }
        let prefer = Prefer::default();
        let answer = runtime
            .ask(
                move |asker| {
                    let mut index = Asking::new(asker);
                    for (request, known) in selected.iter().zip(&state) {
                        if known.is_none() {
                            index.request(&request.key);
                        }
                    }
                    let mut answers = Vec::with_capacity(state.len());
                    for (request, known) in selected.iter().zip(state) {
                        if let Some(answer) = known {
                            answers.push(answer);
                            continue;
                        }
                        let (source, name) = &request.key;
                        let records = index.versions(source, *name).map_err(|error| vec![error])?;
                        answers.push(request.read(&records));
                    }
                    Ok((None, answers))
                },
                async |asks, answers| metadata.serve(cx, &prefer, asks, answers).await,
            )
            .await;
        metadata.end(runtime, ()).await;
        answer
    }
}

/// The metadata service and the resolution instant of an operation. Each solve of the operation shares the service.
pub(super) fn service<'e>(
    cx: &mut Cx<'e>,
    root: &Root,
    packages: &Paths,
    registries: &[(String, String)],
) -> (Metadata<'e>, i64) {
    let (now, jobs) = match cx.lent::<Report>() {
        Some(report) => (report.now, report.jobs),
        None => (instant(), None),
    };
    let (indexes, net, credentials, staged) = match cx.lent::<Origins>() {
        Some(origins) => (
            indexed(origins, registries),
            Some(Arc::clone(&origins.net)),
            Arc::clone(&origins.credentials),
            origins.staged.clone(),
        ),
        None => (Vec::new(), None, Arc::default(), Vec::new()),
    };
    let store = cx.store().map(Path::to_path_buf);
    let cargo = cx.lent::<crate::source::CargoHome>().cloned();
    let jobs = jobs.unwrap_or_else(|| cx.runtime().tokens().count());
    (
        Metadata::new(
            (root.clone(), Arc::clone(cx.names())),
            (packages.clone(), staged),
            (indexes, store, cargo),
            (net, credentials),
            jobs,
        ),
        now,
    )
}

/// The index of `crates-io`, then of each registry of `registries`, the root `[registries]`, where `origins` locates
/// it, each with its checksum log. A mirror is read in place of its registry, and the log stays.
fn indexed(origins: &Origins, registries: &[(String, String)]) -> Vec<Indexed> {
    let names = std::iter::once(CRATES_IO).chain(registries.iter().map(|(name, _)| name.as_str()));
    let log = |name: &str| {
        (origins.logs.iter())
            .find(|(logged, _)| logged == name)
            .map(|(_, log)| Arc::clone(log))
    };
    names
        .filter_map(|name| Some((name.to_owned(), origins.location(registries, name)?, log(name))))
        .collect()
}

pub(super) async fn solve<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    request: &ResolveRequest,
    prefer: Arc<Prefer>,
    now: i64,
) -> Result<(Result<Solution, Conflict>, Vec<Diagnostic>, Stats), Failure> {
    solve_for(cx, metadata, request, prefer, now, None).await
}

/// Shares the metadata service, solver, and validator with Cargo lock projection.
async fn solve_for<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    request: &ResolveRequest,
    prefer: Arc<Prefer>,
    now: i64,
    fixed: Option<super::cargo::Fixed>,
) -> Result<(Result<Solution, Conflict>, Vec<Diagnostic>, Stats), Failure> {
    let runtime = cx.runtime();
    let names = Arc::clone(cx.names());
    let (owned, guide) = (Arc::new(request.clone()), Arc::clone(&prefer));
    let trace = runtime.trace().cloned();
    let resolved = runtime
        .ask(
            move |asker| {
                let index = Asking::new(asker).traced(trace, &names);
                if let Some(fixed) = fixed {
                    super::resolve(
                        &owned,
                        &names,
                        super::cargo::Index::new(index, &names, fixed),
                        now,
                        &prefer,
                    )
                } else {
                    super::resolve(&owned, &names, index, now, &prefer)
                }
            },
            async |asks, answers| metadata.serve(cx, &guide, asks, answers).await,
        )
        .await;
    metadata.flush(runtime);
    let resolution = match resolved {
        Ok(resolution) => resolution,
        Err(Stop::Failed(diagnostic)) => return Err(vec![diagnostic]),
        Err(Stop::Interrupted) => return Err(Vec::new()),
    };
    Ok((resolution.outcome, resolution.diagnostics, resolution.stats))
}

/// The Cargo lock graph of a domain. Native versions stay fixed. The previous Cargo lock supplies
/// preferences for packages outside the native solution. The export writes only the Cargo files.
#[derive(Debug)]
pub(crate) struct CargoLock;

impl Query for CargoLock {
    const NAME: &'static str = "CargoLock";
    type Key = (Root, usize);
    type Value = Lock;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<Lock, Failure> {
        let (root, domain) = key;
        let native = cx.get::<Replayed>(key).await?;
        let outline = cx.get::<project::Load>(root).await?;
        let request = cx.get::<Request>(key).await?;
        let mut request = bounded(&request, native.build.as_ref().map(|pin| &pin.release));
        // The rules judged the native lock. No build has the packages that only `Cargo.lock` adds.
        (request.policy.denied, request.policy.features) = Default::default();
        let file = outline.domains[*domain].cargo_lock();
        let prior = cx.read(&root.dir.join(&file)).await?;
        let previous = match prior.as_deref() {
            Some(bytes) => lock::cargo::read(bytes).map_err(|error| vec![unreadable(&file, bytes, &error)])?,
            None => Vec::new(),
        };
        let read = Read::One((*native).clone());
        let mut prefer = preferences(Some(&read), cx.names(), None, Some(&request)).map_err(resource)?;
        let mut fixed = super::cargo::Fixed::default();
        for record in &native.packages {
            if let Some((name, bucket, source)) = identity_of(&record.identity) {
                fixed
                    .entry((source, cx.intern(&name)?))
                    .or_default()
                    .push((bucket, record.version.clone()));
            }
        }
        for record in &previous {
            let source = cargo_source(record, &request.registries).map(|(source, _)| source);
            if let Some(source) = source {
                prefer.insert(source, cx.intern(&record.name)?, record.version.clone());
            }
        }
        // A package that only the lock rule of Cargo needs keeps the bucket of each of its edges in the `Cargo.lock` of
        // the project. So an edge that matches two buckets keeps the one of Cargo, as the edges of a native record keep
        // those of the native lock.
        let natives: FastSet<&str> = native.packages.iter().map(|record| record.identity.as_str()).collect();
        let package = |held: &lock::cargo::Locked| {
            let (source, _) = cargo_source(held, &request.registries)?;
            let bucket = held.version.compat_bucket();
            Some((identity(&source, &held.name, bucket), source, bucket))
        };
        for (held, children) in previous.iter().zip(lock::cargo::edges(&previous)) {
            let Some((from, source, bucket)) = package(held) else {
                continue;
            };
            if natives.contains(from.as_str()) {
                continue;
            }
            let from = (source, cx.intern(&held.name)?, bucket);
            for child in children {
                let dependency = &previous[child];
                let Some((_, source, bucket)) = package(dependency) else {
                    continue;
                };
                prefer.bind(Some(from.clone()), (source, cx.intern(&dependency.name)?, bucket), None);
            }
        }
        let prefer = Arc::new(prefer);
        let (mut metadata, now) = service(cx, root, &outline.members(*domain), &outline.settings.registries);
        if let Some(reads) = cx.lent::<crate::source::ImportReads>() {
            reads.reuse(*domain, &mut metadata);
        }
        let (outcome, ..) = solve_for(cx, &mut metadata, &request, Arc::clone(&prefer), now, Some(fixed)).await?;
        let solution = outcome.map_err(|_| {
            vec![unsolved(
                "Cargo.lock",
                vec!["the Cargo-only dependencies have no solution with the native versions".to_owned()],
            )]
        })?;
        let mut projected = solved((*native).clone(), &request, &solution, &cx.names().read(), &prefer);
        // The Cargo lock also names dependencies on workspace members. The solution records the member that each edge binds.
        {
            let names = cx.names().read();
            let mut patched = FastMap::<_, Vec<_>>::default();
            for (requirement, bound) in request.requirements.iter().zip(solution.requirements()) {
                if let (None, Target::External(written)) = (bound, &requirement.dep.target) {
                    let owner = request.roots[requirement.member as usize].name;
                    patched
                        .entry(names.text(owner))
                        .or_default()
                        .push(names.text(written.name).to_owned());
                }
            }
            for member in &mut projected.members {
                if let Some(edges) = patched.remove(member.name.as_str()) {
                    member.deps.extend(edges);
                    member.deps.sort();
                    member.deps.dedup();
                }
            }
            for record in solution.records().iter().filter(|record| !record.members().is_empty()) {
                let candidate = record.candidate();
                let held = identity(
                    &candidate.source,
                    names.text(candidate.name),
                    candidate.version.compat_bucket(),
                );
                if let Some(package) = projected.packages.iter_mut().find(|package| package.identity == held) {
                    package
                        .deps
                        .extend(record.members().iter().map(|&member| names.text(member).to_owned()));
                    package.deps.sort();
                    package.deps.dedup();
                }
            }
        }
        checksums(cx, Some(&read), "Cargo.lock", &projected.packages)?;
        metadata
            .prove(cx.runtime(), entering(&solution))
            .await
            .map_err(|error| vec![error])?;
        Ok(projected)
    }
}

/// Sets [`Move::held`] of each move to a version of `solution`.
fn held_back(
    request: &ResolveRequest,
    (names, now, prefer): (&Interner, i64, &Prefer),
    solution: &Solution,
    moves: &mut [Move],
) {
    let records: FastMap<String, &super::Record> = (solution.records().iter())
        .map(|record| {
            let candidate = record.candidate();
            let bucket = candidate.version.compat_bucket();
            (identity(&candidate.source, names.text(candidate.name), bucket), record)
        })
        .collect();
    for moved in moves.iter_mut() {
        if let (Some(to), Some(record)) = (&moved.to, records.get(&moved.identity)) {
            moved.held = held(request, (names, now, prefer), record.versions(), to);
        }
    }
}

/// At most this many moved versions of an import get the proof of their cause.
const CAUSES: usize = 8;

/// Sets [`Move::cause`] of each move of an import. A moved version gets the proof of a solve with its old version
/// pinned.
async fn causes<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    (request, prefer, now): (&ResolveRequest, &Arc<Prefer>, i64),
    moves: &mut [Move],
) -> Result<(), Failure> {
    let mut proved = 0;
    for moved in moves.iter_mut() {
        match (&moved.from, &moved.to) {
            (Some(_), None) => moved
                .cause
                .push("no requirement or edge of the solution binds it".to_owned()),
            (Some(from), Some(_)) if proved < CAUSES => {
                let Some((name, _, source)) = identity_of(&moved.identity) else {
                    continue;
                };
                proved += 1;
                let mut pinned = (**prefer).clone();
                pinned.pin(source, cx.intern(&name)?, from.clone());
                let pinned = Arc::new(pinned);
                let (outcome, ..) = solve(cx, metadata, request, Arc::clone(&pinned), now).await?;
                if let Err(conflict) = outcome {
                    let explanation = explain(cx, metadata, request, pinned, now, conflict).await?;
                    moved
                        .cause
                        .extend(explanation.lines.into_iter().filter(|line| !line.is_empty()));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The newest withheld version in `versions` that exceeds `to` in its bucket, and why.
pub(super) fn held(
    request: &ResolveRequest,
    (names, now, prefer): (&Interner, i64, &Prefer),
    versions: &[super::Candidate],
    to: &Version,
) -> Option<String> {
    let filtered = request.filter(names, versions, now, prefer).ok()?;
    let held = (filtered.excluded.iter())
        .filter(|excluded| {
            matches!(
                excluded.filter,
                super::Filter::PublishAge | super::Filter::Toolchain | super::Filter::Log | super::Filter::Publisher
            )
        })
        .map(|excluded| (&versions[excluded.index], excluded.filter))
        .filter(|(candidate, _)| candidate.version > *to && candidate.version.compat_bucket() == to.compat_bucket())
        .max_by(|(a, _), (b, _)| a.version.cmp(&b.version));
    held.map(|(candidate, filter)| {
        let reason = super::explain::removed(&request.policy, now, candidate, filter);
        format!("newer `{}` {reason}", candidate.version)
    })
}

/// The explanation of `conflict`. Each fix solves on the same metadata service.
pub(super) async fn explain<'e>(
    cx: &mut Cx<'e>,
    metadata: &mut Metadata<'e>,
    request: &ResolveRequest,
    prefer: Arc<Prefer>,
    now: i64,
    conflict: Conflict,
) -> Result<Explanation, Failure> {
    let runtime = cx.runtime();
    let names = Arc::clone(cx.names());
    let (owned, guide) = (Arc::new(request.clone()), Arc::clone(&prefer));
    let trace = runtime.trace().cloned();
    let explained = runtime
        .ask(
            move |asker| {
                super::explain(
                    &owned,
                    &names,
                    Asking::new(asker).traced(trace, &names),
                    now,
                    &prefer,
                    &conflict,
                )
            },
            async |asks, answers| metadata.serve(cx, &guide, asks, answers).await,
        )
        .await;
    metadata.flush(runtime);
    match explained {
        Ok(explanation) => Ok(explanation),
        Err(Stop::Failed(diagnostic)) => Err(vec![diagnostic]),
        Err(Stop::Interrupted) => Err(Vec::new()),
    }
}

/// SR6010 for a conflict in lock `file` at project `root`. SR6015 applies if the conflict depends on
/// unreadable versions.
async fn conflicted(cx: &mut Cx<'_>, root: &Root, file: &str, explanation: Explanation) -> Result<Diagnostic, Failure> {
    let mut error = match explanation.unsupported.is_empty() {
        true => Diagnostic::error("SR6010", format!("the requirements of `{file}` have no solution")),
        false => Diagnostic::error(
            "SR6015",
            format!("the requirements of `{file}` need versions that subrosa cannot read"),
        ),
    };
    if let Some(Key { manifest, path }) = &explanation.key
        && let Some(bytes) = cx.read(&root.native().join(manifest)).await?
        && let Some(span) = span(&bytes, path)
    {
        error = (error.with_source(manifest.clone(), String::from_utf8_lossy(&bytes))).label(span, "required here");
    }
    for line in explanation.lines.iter().filter(|line| !line.is_empty()) {
        error = error.note(line.clone());
    }
    for version in &explanation.unsupported {
        error = error.note(format!("subrosa cannot read {version}"));
    }
    if explanation.fixes.is_empty() {
        return Ok(error.help("no single edit of a requirement or of the policy removes the conflict"));
    }
    Ok((explanation.fixes.into_iter()).fold(error, Diagnostic::help))
}

/// The span of the value at the dotted key `path` of the manifest `bytes`.
pub(crate) fn span(bytes: &[u8], path: &str) -> Option<std::ops::Range<usize>> {
    let document = toml::parse(bytes).ok()?;
    let mut table = document.root();
    let mut segments = path.split('.').peekable();
    while let Some(segment) = segments.next() {
        let node = document.get(table, segment)?;
        if segments.peek().is_none() {
            return Some(node.span.range());
        }
        table = match &node.value {
            toml::Value::Table(table) => table,
            _ => return None,
        };
    }
    None
}

/// The members that each `rust-version` of the project reaches: each member that states it, and each
/// member that a reached member reaches through one edge, also in another domain with no compiler of its own. Such an
/// edge is a member edge, a path edge, or a requirement that a root `[patch]` gives to a member, of the member or of a
/// path package outside the workspace that its path edges reach. A package outside the workspace can also depend on a
/// member that a root `[patch]` gives. The solve of the bound adds such a member ([`Reach::joined`]).
struct Reach {
    /// Each `rust-version` of the project, in order, with each member that it reaches: the index of its domain, and its
    /// place in the request of that domain, sorted.
    bounds: Vec<(Version, Vec<(usize, u32)>)>,
    /// The package of each member of each domain.
    packages: Vec<Vec<Value<project::Package>>>,
    /// The members that the edges of each member reach.
    edges: FastMap<(usize, u32), Vec<(usize, u32)>>,
    /// The members that a root `[patch]` of each domain gives.
    patched: Vec<Vec<u32>>,
}

impl Reach {
    fn serves(&self, (domain, member): (usize, u32), dep: &Dep) -> bool {
        built(&self.packages[domain][member as usize], dep)
    }

    /// Each member that `from` reaches, with `from`, sorted.
    fn closure(&self, from: impl IntoIterator<Item = (usize, u32)>) -> Vec<(usize, u32)> {
        let mut queue: Vec<(usize, u32)> = from.into_iter().collect();
        let mut seen = FastSet::default();
        while let Some(at) = queue.pop() {
            if seen.insert(at) {
                queue.extend(self.edges.get(&at).into_iter().flatten());
            }
        }
        let mut members: Vec<(usize, u32)> = seen.into_iter().collect();
        members.sort_unstable();
        members
    }

    /// The members of `domain`, whose request is `request`, that each bound reaches, as the lock records them: each by
    /// name, sorted, with no binding yet. A solve adds the members of [`Reach::joined`], also from another domain, so
    /// each one that `held`, the read lock, binds is an input too.
    fn inputs(
        &self,
        (domain, request): (usize, &ResolveRequest),
        held: Option<&Lock>,
        names: &Interner,
    ) -> Vec<(String, lock::Bindings)> {
        let name = |member: u32| names.text(request.roots[member as usize].name);
        let patched =
            (self.patched.iter().enumerate()).flat_map(|(of, members)| members.iter().map(move |&member| (of, member)));
        let joins: Vec<&str> = (self.closure(patched).into_iter())
            .filter(|&(of, _)| of == domain)
            .map(|(_, member)| name(member))
            .collect();
        (self.bounds.iter())
            .filter_map(|(bound, members)| {
                let solution = format!("msrv {bound}");
                let mut named: Vec<String> = (members.iter())
                    .filter(|&&(of, _)| of == domain)
                    .map(|&(_, member)| name(member).to_owned())
                    .collect();
                let bound = held.and_then(|held| held.bindings.iter().find(|(name, _)| *name == solution));
                let joined = bound.into_iter().flat_map(|(_, bound)| bound).map(|(member, _)| member);
                named.extend(joined.filter(|member| joins.contains(&member.as_str())).cloned());
                named.sort();
                named.dedup();
                (!named.is_empty()).then(|| (solution, named.into_iter().map(|member| (member, Vec::new())).collect()))
            })
            .collect()
    }

    /// Whether a member that a root `[patch]` of `domain` gives reaches a member of another domain.
    fn crosses(&self, domain: usize) -> bool {
        let patched = self.patched[domain].iter().map(|&member| (domain, member));
        self.closure(patched).iter().any(|&(of, _)| of != domain)
    }

    /// The request of the solution `msrv <bound>` of `domain`, whose request is `request`: the requirements that users
    /// build of each member of `members` in the domain.
    fn request(
        &self,
        (domain, request): (usize, &ResolveRequest),
        bound: &Version,
        members: &[(usize, u32)],
    ) -> ResolveRequest {
        let of: Vec<u32> = (members.iter())
            .filter_map(|&(of, member)| (of == domain).then_some(member))
            .collect();
        let mut msrv = request.clone();
        msrv.requirements.retain(|requirement| {
            of.contains(&requirement.member) && self.serves((domain, requirement.member), &requirement.dep)
        });
        // The first member that states the bound names it in a fix. A member of another domain can state it alone.
        let stated = |member: &&u32| request.roots[**member as usize].rust_version.as_ref() == Some(bound);
        let first = of.iter().find(stated).or_else(|| of.first());
        msrv.policy.msrv = Some((bound.clone(), first.copied().unwrap_or(0)));
        msrv
    }

    /// Only a validated member edge extends an MSRV promise. An inactive optional dependency cannot extend it.
    fn joined(&self, domain: usize, solution: &Solution) -> Vec<(usize, u32)> {
        let named = solution
            .records()
            .iter()
            .flat_map(|record| record.members())
            .filter_map(|name| {
                let member = self.patched[domain]
                    .iter()
                    .find(|&&at| self.packages[domain][at as usize].name == *name)?;
                Some((domain, *member))
            });
        self.closure(named)
    }
}

/// Whether the users of `package` build its entry `dep`: a test edge and an entry of a test, bench, or example crate
/// serve no user.
fn built(package: &project::Package, dep: &Dep) -> bool {
    dep.class != DepClass::Test
        && dep
            .krate
            .is_none_or(|krate| (package.crates.get(krate as usize)).is_some_and(|krate| !krate.kind.dev()))
}

/// The [`Reach`] of the project at `root`, whose outline is `outline`. It reads each path package outside the workspace
/// that a path edge of a member reaches, and none when no member states `rust-version`.
async fn reach(cx: &mut Cx<'_>, root: &Root, outline: &project::Outline) -> Result<Reach, Failure> {
    let mut reach = Reach {
        bounds: Vec::new(),
        packages: vec![Vec::new(); outline.domains.len()],
        edges: FastMap::default(),
        patched: vec![Vec::new(); outline.domains.len()],
    };
    // A project without an MSRV has no cross-domain obligations. Do not request another domain's policy.
    let mut bounded = false;
    for (dir, &domain) in outline.packages.iter().zip(&outline.package_domains) {
        let package = cx.get::<project::Resolve>(&(root.clone(), dir.to_path_buf())).await?;
        bounded |= package.rust_version.is_some();
        reach.packages[domain].push(package);
    }
    if !bounded {
        return Ok(reach);
    }
    let mut requests = Vec::with_capacity(outline.domains.len());
    for domain in 0..outline.domains.len() {
        requests.push(cx.get::<Request>(&(root.clone(), domain)).await?);
    }
    let (mut named, mut placed) = (FastMap::default(), FastMap::default());
    for (domain, request) in requests.iter().enumerate() {
        for (member, at) in (0..).zip(&request.roots) {
            named.insert(at.name, (domain, member));
            placed.insert(at.dir.clone(), (domain, member));
        }
    }
    for (domain, request) in requests.iter().enumerate() {
        reach.patched[domain].extend(
            request
                .patches
                .iter()
                .filter_map(|patch| request.patch_member(patch))
                .filter_map(|member| named.get(&member.name).map(|&(_, at)| at)),
        );
    }
    let mut bounds: Vec<&Version> = (requests.iter().flat_map(|request| &request.roots))
        .filter_map(|member| member.rust_version.as_ref())
        .collect();
    bounds.sort();
    bounds.dedup();
    for &(domain, member) in named.values() {
        let (mut to, mut paths) = (Vec::new(), FastSet::default());
        let mut queue = vec![Value::clone(&reach.packages[domain][member as usize])];
        while let Some(package) = queue.pop() {
            let mut next = Vec::new();
            // The directory of each path dependency, relative to the root.
            let mut dirs = Vec::with_capacity(package.deps.len());
            for dep in &package.deps {
                let path = match &dep.target {
                    Target::External(written) => match &written.source {
                        Source::Path(path) => Some(path),
                        _ => None,
                    },
                    _ => None,
                };
                dirs.push(match path {
                    Some(path) => Some(PathBuf::from(project::inside(cx, &root.dir, path).await?)),
                    None => None,
                });
            }
            {
                let names = cx.names().read();
                for (dep, dir) in package.deps.iter().zip(dirs).filter(|(dep, _)| built(&package, dep)) {
                    match (&dep.target, dir) {
                        (Target::Member(name), _) => to.extend(named.get(name).copied()),
                        (Target::External(_), Some(dir)) => match placed
                            .get(&dir)
                            .filter(|(of, _)| outline.workspace(*of) == outline.workspace(domain))
                        {
                            Some(&at) => to.push(at),
                            None if paths.insert(dir.clone()) => next.push(dir),
                            None => {}
                        },
                        (Target::External(written), None) => {
                            let wanted = (&written.source, written.name, written.version.as_ref());
                            let patched = requests[domain].bound_member(&names, wanted);
                            to.extend(patched.and_then(|patched| named.get(&patched.name).copied()));
                        }
                        (Target::Crate(_), _) => {}
                    }
                }
            }
            for dir in next {
                queue.push(cx.get::<project::Dependency>(&(root.dir.clone(), dir)).await?);
            }
        }
        // A domain with its own compiler builds its files with it for each user.
        to.retain(|&(of, _)| of == domain || outline.named(outline.own(of)).0.is_none());
        reach.edges.insert((domain, member), to);
    }
    for bound in bounds {
        let stated = (named.values().copied())
            .filter(|&(domain, member)| requests[domain].roots[member as usize].rust_version.as_ref() == Some(bound));
        let members = reach.closure(stated);
        reach.bounds.push((bound.clone(), members));
    }
    Ok(reach)
}

/// The records of the solution `name` of `lock`, as a lock of its own.
fn solution_lock(lock: &Lock, name: &str) -> Lock {
    let held = lock.solutions.iter().find(|(held, _)| held == name);
    Lock {
        packages: held.map(|(_, packages)| packages.clone()).unwrap_or_default(),
        ..Lock::default()
    }
}

/// Records in `proved` that differ from `default`. Includes missing identities, changed versions, or
/// edges binding buckets that the corresponding `default` record does not bind.
fn differences(default: &[Package], proved: Vec<Package>) -> Vec<Package> {
    let records = Records::of(default);
    (proved.into_iter())
        .filter(
            |record| match records.find(default, &record.identity).map(|at| &default[at]) {
                Some(held) => held.version != record.version || !record.deps.iter().all(|dep| held.deps.contains(dep)),
                None => true,
            },
        )
        .collect()
}

/// Each package with more than one record in `lock`, with its distinct buckets in order: the duplicates that `sr import`
/// allows. Two sources of one bucket give that bucket once.
pub(crate) fn duplicates(lock: &Lock) -> Vec<(String, Vec<Bucket>)> {
    let mut held: std::collections::BTreeMap<String, Vec<Bucket>> = std::collections::BTreeMap::new();
    for (name, bucket, _) in lock
        .packages
        .iter()
        .filter_map(|package| identity_of(&package.identity))
    {
        held.entry(name).or_default().push(bucket);
    }
    (held.into_iter())
        .filter(|(_, buckets)| buckets.len() > 1)
        .map(|(name, mut buckets)| {
            buckets.sort_unstable();
            buckets.dedup();
            (name, buckets)
        })
        .collect()
}

/// The native source and pinned Git revision of a Cargo lock record.
pub(crate) fn cargo_source(
    package: &lock::cargo::Locked,
    registries: &[(String, String)],
) -> Option<(Source, Option<String>)> {
    let crates_io = |source: &str| {
        source == "registry+https://github.com/rust-lang/crates.io-index" || source == "sparse+https://index.crates.io/"
    };
    match package.git() {
        Some(git) => {
            let revision = Revision::of_hex(&git.revision)?;
            let reference = match git.reference {
                None => GitRef::Branch("HEAD".to_owned()),
                Some((kind, value)) => match kind.as_str() {
                    "rev" if git.revision.starts_with(&value) => GitRef::Rev(git.revision),
                    "rev" => GitRef::Rev(value),
                    "tag" => GitRef::Tag(value),
                    _ => GitRef::Branch(value),
                },
            };
            let url = git.url;
            Some((Source::Git { url, reference }, Some(revision.to_string())))
        }
        None if package.source.as_deref().is_some_and(crates_io) => Some((Source::Registry(CRATES_IO.into()), None)),
        None => {
            let source = package.source.as_deref()?;
            let url = source
                .strip_prefix("sparse+")
                .or_else(|| source.strip_prefix("registry+"))?
                .trim_end_matches('/');
            let (name, _) = registries
                .iter()
                .find(|(_, index)| index.trim_start_matches("sparse+").trim_end_matches('/') == url)?;
            Some((Source::Registry(name.as_str().into()), None))
        }
    }
}

/// Read the original Cargo records before translation removes workspace versions and local edges.
pub(crate) fn cargo_records(bytes: &[u8]) -> Result<Vec<lock::cargo::Locked>, Diagnostic> {
    lock::cargo::read(bytes).map_err(|error| unreadable("Cargo.lock", bytes, &error))
}

/// The translation of the `Cargo.lock` `bytes`: a lock without inputs, which `sr import` writes as `subrosa.lock`.
/// Keep the registry, Git and patched path records of Cargo and the edges of each workspace member.
/// A path dependency has no source either. Only the declared name and version identify a member.
/// The next resolve prefers its versions, keeps its
/// edges, and retains the revision of each git source. A git source without a reference uses `branch = "HEAD"`. A short
/// `rev` expands to its record's full revision, as import writes in the manifest. A dependency that names no one
/// package of the file gives no edge. SR6007 for a `Cargo.lock` that does not read.
pub(crate) fn translate<'a>(
    bytes: &[u8],
    declared: impl IntoIterator<Item = (&'a str, &'a Version)>,
    paths: impl IntoIterator<Item = (&'a str, String)>,
    registries: &[(String, String)],
) -> Result<Lock, Diagnostic> {
    let workspace: FastMap<_, _> = declared.into_iter().collect();
    let locked = cargo_records(bytes)?;
    let paths: FastMap<_, _> = paths.into_iter().collect();
    let records: Vec<_> = locked
        .iter()
        .map(|package| {
            if package.source.is_none()
                && !workspace.contains_key(package.name.as_str())
                && let Some(path) = paths.get(package.name.as_str())
            {
                return Some((Source::Path(path.clone()), None));
            }
            cargo_source(package, registries)
        })
        .collect();
    let identities: Vec<Option<String>> = (locked.iter().zip(&records))
        .map(|(package, record)| {
            let (source, _) = record.as_ref()?;
            Some(identity(source, &package.name, package.version.compat_bucket()))
        })
        .collect();
    let graph = lock::cargo::edges(&locked);
    let edges = |index: usize| {
        let mut deps: Vec<_> = graph[index].iter().filter_map(|&at| identities[at].clone()).collect();
        deps.sort();
        deps.dedup();
        deps
    };
    let (mut packages, mut members) = (Vec::new(), Vec::new());
    for (at, ((package, record), identity)) in locked.iter().zip(&records).zip(&identities).enumerate() {
        let deps = edges(at);
        match (record, identity) {
            (Some((_, revision)), Some(identity)) => packages.push(Package {
                identity: identity.clone(),
                version: package.version.clone(),
                pinned: false,
                revision: revision.clone(),
                dir: None,
                checksum: package.checksum,
                publisher: None,
                targets: Vec::new(),
                requires: Vec::new(),
                deps,
                binds: Vec::new(),
            }),
            _ if package.source.is_none()
                && workspace.get(package.name.as_str()).copied() == Some(&package.version) =>
            {
                members.push(Member {
                    name: package.name.clone(),
                    deps,
                    ..Member::default()
                })
            }
            _ => {}
        }
    }
    Ok(Lock {
        members,
        packages,
        ..Lock::default()
    })
}

/// Whether `lock` is the translation of a `Cargo.lock` ([`translate`]). A translation holds no input, so its
/// `[options]` name no duplicate policy, which each native lock names.
fn translated(lock: &Lock) -> bool {
    lock.options.duplicates.is_empty()
}

/// SR6011 for each of `records`, one complete solution, whose version has another checksum in a table of `read`:
/// `default` or a named solution, of either side. A checksum keys by source, name, and exact version, so it holds when
/// a version moves between solutions. A staged archive of a package verification is exempt.
fn checksums(cx: &mut Cx<'_>, read: Option<&Read>, file: &str, records: &[Package]) -> Result<(), Failure> {
    let Some(read) = read else {
        return Ok(());
    };
    let staged = cx
        .lent::<Origins>()
        .map_or(&[][..], |origins| origins.staged.as_slice());
    let sides = sides(Some(read));
    let tables: Vec<&[Package]> = (sides.iter())
        .flat_map(|lock| std::iter::once(&lock.packages).chain(lock.solutions.iter().map(|(_, table)| table)))
        .map(Vec::as_slice)
        .collect();
    let indexes: Vec<Records> = tables.iter().map(|table| Records::of(table)).collect();
    let errors: Vec<Diagnostic> = (records.iter())
        .filter(|package| {
            !staged.iter().any(|staged| {
                package.version == staged.version
                    && package.checksum == Some(staged.checksum)
                    && identity_of(&package.identity).is_some_and(|(name, _, source)| {
                        name == staged.name
                            && matches!(source, Source::Registry(registry) if registry.as_ref() == staged.registry.as_str())
                    })
            })
        })
        .filter(|package| {
            let Some((name, _, source)) = identity_of(&package.identity) else {
                return false;
            };
            (tables.iter().zip(&indexes)).any(|(table, index)| {
                index.named(table, &name).any(|(at, _, held)| {
                    *held == source
                        && table[at].version == package.version
                        && (table[at].checksum).is_some_and(|checksum| Some(checksum) != package.checksum)
                })
            })
        })
        .map(|package| {
            let name = identity_of(&package.identity)
                .map(|(name, ..)| name)
                .unwrap_or_default();
            let message = format!(
                "the checksum of `{name} {}` in `{file}` differs from the index",
                package.version
            );
            Diagnostic::error("SR6011", message).help(format!(
                "check the registry of the project, then remove the record of `{name}` from `{file}`"
            ))
        })
        .collect();
    match errors.is_empty() {
        true => Ok(()),
        false => Err(errors),
    }
}

/// SR6018 for each version that `prefer` keeps from the lock `file` but that the index of its registry no longer lists,
/// when `solution` moves its bucket to another version. A yanked version stays listed, so only a version that the
/// registry removed fails. An `offline` resolve reads stored index files, which can predate the lock: SR7007.
fn delisted(
    (prefer, moving): (&Prefer, Option<&[String]>),
    (file, offline): (&str, bool),
    solution: &Solution,
    names: &Interner,
) -> Result<(), Failure> {
    let mut errors = Vec::new();
    for record in solution.records() {
        let candidate = record.candidate();
        let kept = prefer.versions(&candidate.source, candidate.name);
        let name = names.text(candidate.name);
        let Source::Registry(registry) = &candidate.source else {
            continue;
        };
        let moves = moving.is_some_and(|moving| moving.is_empty() || moving.iter().any(|moved| moved == name));
        if moves || candidate.log == Logged::Staged || kept.contains(&candidate.version) {
            continue;
        }
        let bucket = candidate.version.compat_bucket();
        for version in kept.iter().filter(|version| version.compat_bucket() == bucket) {
            if record.versions().iter().all(|listed| listed.version != *version) {
                errors.push(match offline {
                    false => {
                        let message =
                            format!("`{name} {version}` of `{file}` is no longer in the index of `{registry}`");
                        Diagnostic::error("SR6018", message).help(format!(
                            "check why the registry removed it, then run `sr update {name}`"
                        ))
                    }
                    true => crate::source::offline(format!(
                        "`{name} {version}` of `{file}` is not in the copy of the index of `{registry}` that the \
                         store holds, and subrosa runs offline"
                    )),
                });
            }
        }
    }
    match errors.is_empty() {
        true => Ok(()),
        false => Err(errors),
    }
}

/// The edge of a package that names the source of the replacement itself, as a fork names its own package by path. It
/// has no registry to replace, and Cargo counts the patch as used.
fn inner_edge(patch: &Patch, solution: &Solution, names: &Interner) -> Option<String> {
    if matches!(patch.source, Source::Registry(_)) {
        return None;
    }
    solution.records().iter().find_map(|from| {
        from.edges().iter().find_map(|&(_, to)| {
            let to = solution.records()[to as usize].candidate();
            let selected = names.text(to.name) == patch.name && to.source == patch.source;
            (selected && patch.accepts(None, Some(&to.version))).then(|| {
                let (from, source) = (names.text(from.candidate().name), source_suffix(&to.source));
                format!(
                    "`{from}` names this source and selects `{} {}{source}`",
                    patch.name, to.version
                )
            })
        })
    })
}

/// A member declaration also states that the named member provides this package, even without an incoming edge.
/// A partial request cannot decide whether another domain uses a global patch.
fn check_patches(
    (outline, domain, reach): (&project::Outline, usize, &Reach),
    (request, solution): (&ResolveRequest, &Solution),
    lock: &mut Lock,
    names: &Interner,
) -> Result<(), Failure> {
    if request.patches.is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut held = Vec::new();
    for patch in &request.patches {
        if lock
            .patch_use
            .binary_search_by(|(key, _)| key.as_str().cmp(patch.key()))
            .is_ok()
        {
            continue;
        }
        if let Some(member) = request.patch_member(patch)
            && names.text(member.name) == patch.name
            && patch.accepts(None, member.version.as_ref())
        {
            held.push((
                patch.key().to_owned(),
                format!("workspace member `{}` provides `{}`", member.dir.display(), patch.name),
            ));
        } else if let Some(edge) = inner_edge(patch, solution, names) {
            held.push((patch.key().to_owned(), edge));
        } else if patch.domain.is_some() || outline.domains.len() == 1 {
            missing.push(patch);
        }
    }
    if !held.is_empty() {
        lock.patch_use.extend(held);
        lock.patch_use.sort_unstable();
    }
    if missing.is_empty() {
        return Ok(());
    }

    // Explain a wrong registry or workspace only on failure. Do not open any other lock or index.
    let mut edges = FastMap::default();
    let selected = solution.records().iter().flat_map(|record| {
        record
            .edges()
            .iter()
            .map(move |&(at, _)| &record.candidate().deps[at as usize])
    });
    for dep in request
        .requirements
        .iter()
        .map(|requirement| &requirement.dep)
        .chain(selected)
    {
        if let Target::External(written) = &dep.target {
            edges.entry(names.text(written.name)).or_insert(written);
        }
    }
    let mut elsewhere = FastMap::default();
    for (other, members) in reach.packages.iter().enumerate().filter(|(other, _)| *other != domain) {
        for dep in members.iter().flat_map(|member| &member.deps) {
            if let Target::External(written) = &dep.target {
                elsewhere
                    .entry(names.text(written.name))
                    .or_insert(&outline.domains[other].name);
            }
        }
    }
    Err(missing
        .into_iter()
        .map(|patch| {
            let reason = if let Some(reason) = solution.rejected.get(patch.key()) {
                reason.clone()
            } else if let Some(dep) = edges.get(patch.name.as_str()) {
                let reason = match request.indexed(&dep.source) {
                    Source::Registry(registry) => format!("the dependency uses a different registry `{registry}`"),
                    _ => "the dependency already names an explicit source".to_owned(),
                };
                format!(
                    "`{} {}`{} – {reason}",
                    patch.name,
                    requirement_text(dep.version.as_ref()),
                    source_suffix(&dep.source)
                )
            } else if let Some(other) = elsewhere.get(patch.name.as_str()) {
                format!("a dependency on `{}` belongs to domain `{other}`", patch.name)
            } else {
                "no selected dependency requires this replacement in this domain".to_owned()
            };
            unused(patch, &outline.domains[domain].name).note(reason)
        })
        .collect())
}

fn unused(patch: &Patch, domain: &str) -> Diagnostic {
    let message = format!(
        "the `[patch]` entry `{}` matches nothing in the resolved graph",
        patch.key()
    );
    Diagnostic::error("SR6013", message)
        .note(format!(
            "subrosa.toml, domain `{domain}`, package `{}`, replacement {}",
            patch.name,
            patched(patch)
        ))
        .help("remove the entry, or require the package that it replaces")
}

/// Each entry of `[policy.allow] duplicates` that names a bucket of its package that no solution of `locks` holds
/// (SR6005), also not that of a tool. An entry that `sr import` wrote gives a warning, so a version that moves fails no
/// resolve.
pub(crate) fn gone<'a>(settings: &project::Settings, locks: impl Iterator<Item = &'a Lock>) -> Vec<Diagnostic> {
    let now = instant();
    let mut entries = (settings.allow.iter())
        .filter(|entry| entry.rule == "duplicates" && entry.expires.is_none_or(|expires| now < expires))
        .peekable();
    if entries.peek().is_none() {
        return Vec::new();
    }
    let held: FastSet<_> = locks
        .flat_map(|lock| (lock.records()).chain(lock.tools.iter().flat_map(|tool| &tool.packages)))
        .filter_map(|package| identity_of(&package.identity))
        .map(|(name, bucket, _)| (name, bucket))
        .collect();
    entries
        .filter_map(|entry| {
            let (Scope::Package(package) | Scope::Registry(package)) = &entry.scope;
            let missing: Vec<String> = (entry.buckets.iter())
                .filter(|&&bucket| !held.contains(&(package.clone(), bucket)))
                .map(ToString::to_string)
                .collect();
            let message = format!(
                "the entry of `{package}` in `[policy.allow] duplicates` names a bucket that no solution holds: {}",
                missing.join(", ")
            );
            let report = match entry.imported() {
                true => Diagnostic::warning("SR6005", message),
                false => Diagnostic::error("SR6005", message),
            };
            (!missing.is_empty()).then(|| report.help("remove the entry, or each bucket that no solution holds"))
        })
        .collect()
}

/// Whether the root manifest holds an entry that only the locks of all its domains can disprove (see [`unmatched`]).
pub(crate) fn needs_each_lock(outline: &project::Outline) -> bool {
    let settings = &outline.settings;
    outline.domains.len() > 1
        && (!settings.patches.is_empty() || settings.allow.iter().any(|entry| entry.rule == "duplicates"))
}

/// The errors of each entry of the root manifest that no domain uses: a replacement with no `domain` (SR6013), and an
/// allowed duplicate (SR6005). Only a complete collection of validated domain locks can disprove one.
pub(crate) fn unmatched<'a>(
    settings: &project::Settings,
    locks: impl Iterator<Item = &'a Lock> + Clone,
) -> Result<(), Failure> {
    let mut errors = gone(settings, locks.clone());
    errors.retain(|entry| entry.severity == Severity::Error);
    if settings.patches.iter().any(|patch| patch.domain.is_none()) {
        let used: FastSet<_> = locks
            .flat_map(|lock| lock.patch_use.iter().map(|(key, _)| key.as_str()))
            .collect();
        let unmet = (settings.patches.iter()).filter(|patch| patch.domain.is_none() && !used.contains(patch.key()));
        errors.extend(unmet.map(|patch| unused(patch, "all")));
    }
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// The bytes of the lock file at `path`, `None` when it does not exist. Its stat is an input without a stamp. Thus, a
/// written lock retains no racy stamp, and the next run reads nothing.
async fn read_lock(cx: &mut Cx<'_>, path: &Path) -> Result<Option<Arc<crate::sys::rt::Bytes>>, Failure> {
    if let Some(bytes) = cx.proposed(path) {
        return Ok(Some(bytes));
    }
    cx.get::<Written>(&path.to_path_buf()).await?;
    let runtime = cx.runtime();
    let (owned, budget) = (path.to_path_buf(), runtime.buffers().clone());
    match runtime.blocking(0, move || crate::sys::fs::read(&owned, &budget)).await {
        Ok((_, bytes)) => Ok(bytes.map(Arc::new)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(crate::engine::inputs::unreadable(path, &error)),
    }
}

/// The build toolchain record for the channel `channel` of the lock `file` of the project at `root`: that of the project
/// in `subrosa.lock`, or that of a domain in its own lock. Uses the lock while its channel matches. Chooses the newer merge
/// side, or otherwise the channel manifest record in the lent dist. `None` with neither, and for a channel that names no
/// manifest. The errors of [`Role::published`].
pub(crate) async fn pinned(
    cx: &mut Cx<'_>,
    root: &Root,
    file: &str,
    channel: Option<&str>,
) -> Result<Option<lock::Toolchain>, Failure> {
    let read = read_lock(cx, &root.native().join(file))
        .await?
        .as_deref()
        .map(|bytes| lock::read(bytes));
    // `Locked` reports a lock that does not read.
    let sides = sides(read.as_ref().and_then(|read| read.as_ref().ok()));
    let role = Role::Build(channel.unwrap_or("stable"));
    if let Some(held) = role.held(&sides) {
        return Ok(Some(held));
    }
    if channel.is_none()
        && let Some(store) = cx.store()
    {
        let dir = Store::new(store.to_path_buf()).toolchains("default");
        if let Some(pin) = cx.get::<crate::toolchain::inventory::User>(&dir).await?.as_ref() {
            return Ok(Some(pin.clone()));
        }
    }
    role.published(cx, (root, file), &sides).await
}

fn sides(read: Option<&Read>) -> Vec<&Lock> {
    match read {
        Some(Read::One(lock)) => vec![lock],
        Some(Read::Merge(ours, theirs)) => vec![ours, theirs],
        None => Vec::new(),
    }
}

/// The role of a toolchain record of `subrosa.lock`.
#[derive(Clone, Copy)]
enum Role<'r> {
    /// `[toolchain.build]`, for the `[toolchain] channel` of the root, or `stable`.
    Build(&'r str),
    /// `[msrv."<release>"]`, the exact stable toolchain of a `rust-version`.
    Minimum(&'r Version),
    /// `[toolchain.nightly]`, for the input `[toolchain] nightly`, or `nightly`.
    Nightly(&'r str),
}

impl Role<'_> {
    /// The channel of the role: the name of its channel manifest, and of a local toolchain for it.
    fn channel(self) -> String {
        match self {
            Self::Build(channel) | Self::Nightly(channel) => channel.to_owned(),
            Self::Minimum(release) => release.to_string(),
        }
    }

    fn records(self, lock: &Lock) -> &[lock::Toolchain] {
        match self {
            Self::Build(_) => lock.build.as_deref().map_or(&[], std::slice::from_ref),
            Self::Minimum(_) => &lock.msrv,
            Self::Nightly(_) => lock.nightly.as_deref().map_or(&[], std::slice::from_ref),
        }
    }

    fn takes(self, record: &lock::Toolchain) -> bool {
        match self {
            Self::Build(channel) | Self::Nightly(channel) => record.channel == channel,
            Self::Minimum(release) => record.release == *release,
        }
    }

    /// The SR6008 of a new record of the role in `file`, which `option` forbids: the input that it changes, and how to add
    /// the record.
    fn locked(self, file: &str, option: &str) -> Diagnostic {
        let error = Diagnostic::error("SR6008", format!("`{file}` needs a change, and `{option}` forbids it"));
        match self {
            Self::Build(_) => error.note("changed: the build toolchain (`[toolchain] channel`)"),
            // Only an MSRV context reads the record, and `sr lock` reads no dist for it.
            Self::Minimum(release) => error
                .note(format!("changed: the toolchain of `rust-version` {release}"))
                .help(format!(
                    "run `sr check --msrv` once without `{option}`, then commit `{file}`"
                )),
            // Only a request with a sanitizer reads the record, and `sr lock` reads no dist for it.
            Self::Nightly(channel) => error
                .note(format!("changed: the toolchain of the `nightly` role (`{channel}`)"))
                .help(format!("run the command once without `{option}`, then commit `{file}`")),
        }
    }

    /// The newer record of the role that the sides of the read lock hold.
    fn held(self, sides: &[&Lock]) -> Option<lock::Toolchain> {
        (sides.iter().flat_map(|lock| self.records(lock)))
            .filter(|record| self.takes(record))
            .max_by_key(|record| (&record.release, &record.date))
            .cloned()
    }

    /// Keeps the recorded toolchain or acquires the role when the command requests it.
    async fn record(
        self,
        cx: &mut Cx<'_>,
        at: (&Root, &str),
        sides: &[&Lock],
        acquire: bool,
    ) -> Result<Option<lock::Toolchain>, Failure> {
        match self.held(sides) {
            None if acquire => self.published(cx, at, sides).await,
            held => Ok(held),
        }
    }

    /// The record of the role from its channel manifest in the lent dist, for the lock `file` with the sides `sides`.
    /// `None` when a machine key names a local toolchain for the channel, for a channel that names no manifest, and with
    /// no dist while `sides` hold no record of this kind.
    ///
    /// # Errors
    ///
    /// SR6006 with no dist for a held record of this kind that the role does not take, for a manifest that does not
    /// read, and for a manifest of another release. SR6008 under `--locked`, but for the lock of a trial at `root`:
    /// `Cargo.lock` holds no toolchain, so the trial completes its own lock (owner, 2026-12-03).
    async fn published(
        self,
        cx: &mut Cx<'_>,
        (root, file): (&Root, &str),
        sides: &[&Lock],
    ) -> Result<Option<lock::Toolchain>, Failure> {
        let channel = self.channel();
        let local = crate::toolchain::Selection {
            channel: Some(channel.clone()),
            ..crate::toolchain::Selection::default()
        };
        if crate::toolchain::has_local(cx, &local).await? || crate::toolchain::manifest(&channel).is_none() {
            return Ok(None);
        }
        let Some(dist) = dist(cx).await? else {
            if sides.iter().all(|lock| self.records(lock).is_empty()) {
                return Ok(None);
            }
            let message =
                format!("the toolchain `{channel}` needs its channel manifest, and no `dist` key names a dist");
            return Err(vec![Diagnostic::error("SR6006", message)]);
        };
        if let Some(option) = cx
            .lent::<Report>()
            .and_then(|report| report.locked)
            .filter(|_| root.trial.is_none())
        {
            return Err(vec![self.locked(file, option)]);
        }
        match published(cx, &channel, &dist).await? {
            Some(record) if !self.takes(&record) => {
                let message = format!("the channel manifest of `{channel}` in the dist names another `rustc`");
                Err(vec![Diagnostic::error("SR6006", message)])
            }
            record => Ok(record),
        }
    }
}

/// The record of the channel `channel` that an update of all packages gives for the held record `held`:
/// that of its channel manifest in the lent dist. A machine key that names a local toolchain for the channel
/// or for the name of `held` keeps `held`, and so does a missing dist. A dated channel gives its record again.
async fn updated(
    cx: &mut Cx<'_>,
    (channel, held): (&str, Option<lock::Toolchain>),
) -> Result<Option<lock::Toolchain>, Failure> {
    let local = crate::toolchain::Selection {
        channel: Some(channel.to_owned()),
        pin: held.clone(),
        ..crate::toolchain::Selection::default()
    };
    match dist(cx).await? {
        Some(dist) if !crate::toolchain::has_local(cx, &local).await? => published(cx, channel, &dist).await,
        _ => Ok(held),
    }
}

/// The dist of Rust, from the machine key `dist`: a directory in the layout of
/// `static.rust-lang.org/dist`, or its URL. `None` when it names none.
pub(crate) async fn dist(cx: &mut Cx<'_>) -> Result<Option<Location>, Failure> {
    let dist = cx.get::<project::config::Machine>(&"dist".to_owned()).await?;
    Ok((*dist).as_deref().filter(|dist| !dist.is_empty()).map(Location::parse))
}

/// The build toolchain record for `channel` from its manifest in `dist`. The store supplies
/// it when it holds that manifest. `None` for a channel that names no manifest. SR6006 for a manifest
/// that does not read.
pub(crate) async fn published(
    cx: &mut Cx<'_>,
    channel: &str,
    dist: &Location,
) -> Result<Option<lock::Toolchain>, Failure> {
    let Some(relative) = crate::toolchain::manifest(channel) else {
        return Ok(None);
    };
    let (manifest, bytes) = crate::toolchain::current(cx, dist, &relative).await?;
    let shown = match dist {
        Location::Dir(dir) => dir.join(&relative).display().to_string(),
        Location::Url(base) => format!("{base}/{relative}"),
    };
    let unavailable = |message: String| vec![Diagnostic::error("SR6006", message)];
    let (release, date, commit) = crate::toolchain::published(&bytes)
        .ok_or_else(|| unavailable(format!("`{shown}` is not a channel manifest")))?;
    Ok(Some(lock::Toolchain {
        channel: channel.to_owned(),
        release,
        date,
        commit,
        manifest,
    }))
}

/// The record of the build toolchain for the stable release of the key, from its channel manifest in the lent dist,
/// under the channel `stable`, so `sr update` moves it. `None` with no dist, for a key that names no manifest, and for a
/// manifest that names another release. The errors of [`published`].
#[derive(Debug)]
pub(crate) struct Stable;

impl Query for Stable {
    const NAME: &'static str = "Stable";
    type Key = String;
    type Value = Option<lock::Toolchain>;

    async fn compute(cx: &mut Cx<'_>, release: &String) -> Result<Option<lock::Toolchain>, Failure> {
        let Some(dist) = dist(cx).await? else {
            return Ok(None);
        };
        let record = published(cx, release, &dist).await?;
        Ok(
            (record.filter(|record| record.release.to_string() == *release)).map(|record| lock::Toolchain {
                channel: "stable".to_owned(),
                ..record
            }),
        )
    }
}

/// The current time, in seconds since the Unix epoch: the resolution instant of an operation.
#[must_use]
pub fn instant() -> i64 {
    crate::sys::fs::nanos(std::time::SystemTime::now()) / 1_000_000_000
}

/// The lock file of the domain `index`, named `name`, beside the root manifest: `subrosa.lock` for the default domain and
/// `subrosa.<name>.lock` for another.
#[must_use]
pub fn file(index: usize, name: &str) -> String {
    match index {
        0 => crate::LOCK.to_owned(),
        _ => format!("{}.{name}.lock", crate::LOCK.trim_end_matches(".lock")),
    }
}

/// Manifest locations of requirements. Gives each member entry by key path and each shared
/// requirement by name. The lock keeps the order of the manifests, so it merges as they do.
#[derive(Debug, Default)]
struct Order {
    members: Vec<FastMap<String, usize>>,
    shared: FastMap<String, usize>,
}

async fn order(
    cx: &mut Cx<'_>,
    root: &Root,
    (outline, domain): (&project::Outline, usize),
    request: &ResolveRequest,
) -> Result<Order, Failure> {
    let mut order = Order::default();
    for member in &request.roots {
        let package = cx.get::<project::Resolve>(&(root.clone(), member.dir.clone())).await?;
        let names = cx.names().read();
        let mut places = FastMap::default();
        for (place, dep) in package.deps.iter().enumerate() {
            places
                .entry(super::request::entry(&package, dep, &names))
                .or_insert(place);
        }
        order.members.push(places);
    }
    let names = cx.names().read();
    for (place, requirement) in outline.domains[domain].requirements.iter().enumerate() {
        order
            .shared
            .entry(names.text(requirement.name).to_owned())
            .or_insert(place);
    }
    Ok(order)
}

/// The inputs of `request` as a lock with no record. Each line holds what one entry of a
/// manifest writes. A shared requirement has one `[shared]` line with version and source. Each use has a member line
/// containing only that use's keys. The lines take the places of `order`, ties by text.
fn inputs(request: &ResolveRequest, names: &Interner, order: &Order) -> Lock {
    let policy = &request.policy;
    let options = Options {
        duplicates: policy.duplicates.to_owned(),
        min_publish_age: age(policy.min_publish_age),
        targets: (!request.targets.is_empty()).then(|| request.targets.clone()),
        allow: policy.allow.iter().map(allowance).collect(),
        registries: request.registries.clone(),
    };
    let patch = (request.patches.iter())
        .map(|patch| (patch.key().to_owned(), patched(patch)))
        .collect();
    let mut members: Vec<Member> = (request.roots.iter())
        .map(|member| Member {
            name: names.text(member.name).to_owned(),
            dir: project::display(&member.dir, "").trim_end_matches('/').to_owned(),
            links: member.links.map(|links| names.text(links).to_owned()),
            rust_version: member.rust_version.as_ref().map(ToString::to_string),
            requires: Vec::new(),
            deps: Vec::new(),
            binds: Vec::new(),
        })
        .collect();
    let mut shared: Vec<(usize, String, String)> = Vec::new();
    let mut lined: FastSet<&str> = FastSet::default();
    let mut lines: Vec<Vec<(usize, &str, String)>> = vec![Vec::new(); members.len()];
    for requirement in request.requirements.iter().chain(&request.removed) {
        let member = requirement.member as usize;
        let place = (order.members.get(member)).and_then(|places| places.get(&requirement.entry));
        let mut parts = vec![format!("key = {}", toml::quote(&requirement.entry))];
        match &requirement.dep.target {
            Target::External(written) if written.shared => {
                if lined.insert(&requirement.id.path) {
                    let mut line = vec![format!("key = {}", toml::quote(&requirement.id.path))];
                    written_parts(&requirement.dep, names, &mut line);
                    if !written.features.is_empty() {
                        line.push(format!("features = {}", listed(&written.features, names)));
                    }
                    if written.default_features == Some(false) {
                        line.push("default-features = false".to_owned());
                    }
                    let place = (order.shared.get(names.text(written.name))).copied();
                    let line = format!("{{ {} }}", line.join(", "));
                    shared.push((place.unwrap_or(usize::MAX), requirement.id.path.clone(), line));
                }
                // The use writes what it adds to the shared requirement.
                let mut used = requirement.dep.clone();
                let spec = used.spec.get_or_insert_with(Box::default);
                spec.features.retain(|feature| !written.features.contains(feature));
                let (own, base) = (spec.default_features, written.default_features.unwrap_or(true));
                spec.default_features = own || !base;
                let raised = own && !base;
                let listed = !spec.features.is_empty();
                use_parts(&used, names, &mut parts);
                if raised {
                    parts.insert(1 + usize::from(listed), "default-features = true".to_owned());
                }
            }
            _ => {
                written_parts(&requirement.dep, names, &mut parts);
                use_parts(&requirement.dep, names, &mut parts);
            }
        }
        let line = format!("{{ {} }}", parts.join(", "));
        let table = requirement.entry.rsplit_once('.').map_or("", |(table, _)| table);
        lines[member].push((place.copied().unwrap_or(usize::MAX), table, line));
    }
    for (member, mut lines) in members.iter_mut().zip(lines) {
        lines.sort_unstable();
        // Two crates of different kinds can share a name, and other crates can stand between them.
        for (_, table, line) in lines {
            match member.requires.iter_mut().find(|(name, _)| name == table) {
                Some((_, lines)) => lines.push(line),
                None => member.requires.push((table.to_owned(), vec![line])),
            }
        }
    }
    members.sort_by(|a, b| a.name.cmp(&b.name));
    shared.sort_unstable();
    Lock {
        options,
        patch,
        shared: shared.into_iter().map(|(_, _, line)| line).collect(),
        members,
        ..Lock::default()
    }
}

/// Whether `lock` holds the inputs of `inputs`: each value but the records and the bindings of the members. The
/// toolchain of each `rust-version` and the members that each bound reaches are inputs too. A list of
/// lines is a set, so a reorder of a manifest changes no input, and the lock keeps the order that wrote it.
fn same_inputs(lock: &Lock, inputs: &Lock) -> bool {
    fn sorted<'l>(lines: impl Iterator<Item = &'l String>) -> Vec<&'l String> {
        let mut lines: Vec<_> = lines.collect();
        lines.sort_unstable();
        lines
    }
    // Bindings are outputs. Every other member field is an input.
    fn fields(member: &Member) -> (&String, &String, &Option<String>, &Option<String>) {
        let Member {
            name,
            dir,
            links,
            rust_version,
            requires: _,
            deps: _,
            binds: _,
        } = member;
        (name, dir, links, rust_version)
    }
    lock.options == inputs.options
        && lock.patch == inputs.patch
        && lock.msrv == inputs.msrv
        && lock.nightly == inputs.nightly
        && reaches(lock) == reaches(inputs)
        && (lock.shared == inputs.shared || sorted(lock.shared.iter()) == sorted(inputs.shared.iter()))
        && lock.members.len() == inputs.members.len()
        && lock.members.iter().zip(&inputs.members).all(|(left, right)| {
            fields(left) == fields(right)
                && (left.requires == right.requires || sorted(left.lines()) == sorted(right.lines()))
        })
}

/// Each member that the bound of each named solution of `lock` reaches, in solution and member order.
fn reaches(lock: &Lock) -> Vec<(&str, &str)> {
    let mut reached: Vec<_> = (lock.bindings.iter())
        .flat_map(|(name, members)| members.iter().map(move |(member, _)| (name.as_str(), member.as_str())))
        .collect();
    reached.sort_unstable();
    reached
}

/// Check the locked versions and requirements on replay. On both write and replay, bind the proof
/// to each path package that claims a native library. Only the solver sees the other packages' claims.
async fn path_inputs(
    cx: &mut Cx<'_>,
    root: &Root,
    members: Option<&Paths>,
    lock: &Lock,
    policy: Option<B3>,
) -> Result<(bool, Option<B3>), Failure> {
    let mut owners = Vec::new();
    for package in lock.records().chain(lock.tools.iter().flat_map(|tool| &tool.packages)) {
        if !package.identity.contains(" (path ") {
            continue;
        }
        let Some((_, _, Source::Path(dir))) = identity_of(&package.identity) else {
            continue;
        };
        let read = cx
            .get::<project::Dependency>(&(root.dir.clone(), PathBuf::from(&dir)))
            .await?;
        if let Some(members) = members {
            let candidate = path_candidate(cx, root, members, &read, &dir).await?;
            if candidate.version != package.version
                || path_requires(&candidate.deps, &cx.names().read()) != package.requires
            {
                return Ok((false, None));
            }
        }
        if let Some(links) = read.links {
            owners.push((&package.identity, links));
        }
    }
    if owners.is_empty() {
        return Ok((true, policy));
    }
    let names = cx.names().read();
    let mut key = Encoder::new(Domain::Fingerprint);
    key.str("path package links");
    key.option(policy.as_ref(), Encoder::digest);
    key.seq(&owners, |key, (identity, links)| {
        key.str(identity);
        key.str(names.text(*links));
    });
    Ok((true, Some(key.finish())))
}

/// The lock of `solution`: `inputs`, with the records of the solution and the bindings of each member. A prerelease
/// that `prefer` pins is `pinned`.
fn solved(mut inputs: Lock, request: &ResolveRequest, solution: &Solution, names: &Interner, prefer: &Prefer) -> Lock {
    inputs.patch_use.clone_from(&solution.patches);
    let identities: Vec<String> = (solution.records().iter())
        .map(|record| {
            let candidate = record.candidate();
            identity(
                &candidate.source,
                names.text(candidate.name),
                candidate.version.compat_bucket(),
            )
        })
        .collect();
    let bound = |indices: &mut dyn Iterator<Item = u32>| {
        let mut deps: Vec<_> = indices.map(|index| &identities[index as usize]).collect();
        deps.sort_unstable();
        deps.dedup();
        deps.into_iter().cloned().collect()
    };
    let mut bindings = vec![Vec::new(); request.roots.len()];
    for (requirement, &record) in request.requirements.iter().zip(solution.requirements()) {
        if let Some(record) = record {
            bindings[requirement.member as usize].push(record);
        }
    }
    let roots = roots(request, names);
    for locked in &mut inputs.members {
        if let Some(&at) = roots.get(locked.name.as_str()) {
            locked.deps = bound(&mut bindings[at].iter().copied());
        }
    }
    let targets = applies(request, solution);
    let mut packages: Vec<Package> = (solution.records().iter().zip(&identities).zip(targets))
        .map(|((record, identity), targets)| {
            let candidate = record.candidate();
            let requires = match candidate.source {
                Source::Path(_) => path_requires(&candidate.deps, names),
                _ => Vec::new(),
            };
            let pinned = candidate.pinned.as_deref();
            Package {
                identity: identity.clone(),
                version: candidate.version.clone(),
                revision: pinned.map(|pinned| pinned.revision.to_string()),
                dir: pinned.map(|pinned| pinned.dir.clone()).filter(|dir| !dir.is_empty()),
                pinned: !candidate.version.pre.is_empty()
                    && prefer.pinned(&candidate.source, candidate.name) == Some(&candidate.version),
                checksum: candidate.checksum,
                publisher: match &candidate.log {
                    Logged::Entry(entry) => Some(entry.publisher.clone()),
                    Logged::Unchecked | Logged::Absent | Logged::Staged => None,
                },
                targets,
                requires,
                deps: bound(&mut record.edges().iter().map(|&(_, to)| to)),
                binds: Vec::new(),
            }
        })
        .collect();
    packages.sort_by(|a, b| a.identity.cmp(&b.identity));
    // Each edge and each requirement that binds another record than rule 9 derives from the records of its owner: a
    // newer record that it matches declares no feature that it asks. Its owner holds the record in `binds`.
    let records = Records::of(&packages);
    let unbound = |(deps, git): (&[String], Option<&Source>), dep: &Dep, to: &str| {
        let derived = binding((&packages, &records), request, (deps, &[], git), dep, names);
        let Target::External(written) = &dep.target else {
            return None;
        };
        (!matches!(derived, Bound::Record(record, _) if record.identity == to)).then(|| lock::Bind {
            version: requirement_text(written.version.as_ref()),
            record: to.to_owned(),
        })
    };
    let mut held: Vec<(Option<usize>, usize, lock::Bind)> = Vec::new();
    for (record, identity) in solution.records().iter().zip(&identities) {
        let Some(at) = records.find(&packages, identity) else {
            continue;
        };
        let git = records.parsed[at].as_ref().map(|(_, source)| source);
        for &(edge, to) in record.edges() {
            let dep = &record.candidate().deps[edge as usize];
            let to = &identities[to as usize];
            held.extend(unbound((&packages[at].deps, git), dep, to).map(|bind| (None, at, bind)));
        }
    }
    for (requirement, &record) in request.requirements.iter().zip(solution.requirements()) {
        let member = names.text(request.roots[requirement.member as usize].name);
        let (Some(record), Some(at)) = (record, inputs.members.iter().position(|locked| locked.name == member)) else {
            continue;
        };
        let to = &identities[record as usize];
        let bind = unbound((&inputs.members[at].deps, None), &requirement.dep, to);
        held.extend(bind.map(|bind| (Some(at), at, bind)));
    }
    for (member, at, bind) in held {
        let binds = match member {
            Some(_) => &mut inputs.members[at].binds,
            None => &mut packages[at].binds,
        };
        if !binds.contains(&bind) {
            binds.push(bind);
            binds.sort_by(|a, b| (&a.version, &a.record).cmp(&(&b.version, &b.record)));
        }
    }
    inputs.packages = packages;
    inputs
}

/// Declared targets reached by each requirement that binds a `solution` record. Omits the set
/// when the record applies to every declared target. An index states no crate kinds, so an edge can be in the host
/// role, and its condition never narrows them.
fn applies(request: &ResolveRequest, solution: &Solution) -> Vec<Vec<String>> {
    let count = request.targets.len();
    let mut on = vec![vec![false; count]; solution.records().len()];
    let (mut pending, each) = (Vec::new(), (0..super::narrow(count)).collect());
    for (requirement, &record) in request.requirements.iter().zip(solution.requirements()) {
        let Some(record) = record else {
            continue;
        };
        for &target in requirement.targets.as_ref().unwrap_or(&each) {
            on[record as usize][target as usize] = true;
        }
        pending.push(record as usize);
    }
    while let Some(record) = pending.pop() {
        // The take leaves no target here, so an edge from the record to itself changes nothing.
        let from = std::mem::take(&mut on[record]);
        for &(_, to) in solution.records()[record].edges() {
            let to = to as usize;
            if (from.iter().zip(&on[to])).any(|(&from, &held)| from && !held) {
                (on[to].iter_mut().zip(&from)).for_each(|(held, &from)| *held |= from);
                pending.push(to);
            }
        }
        on[record] = from;
    }
    (on.into_iter())
        .map(|on| match on.iter().all(|&on| on) {
            true => Vec::new(),
            false => (request.targets.iter().zip(on))
                .filter(|&(_, on)| on)
                .map(|(target, _)| target.clone())
                .collect(),
        })
        .collect()
}

/// The preferences of the solution `name` of the read lock `read`: its versions, then the version of each
/// of `packages`, the `default` records of its domain.
fn minimum_prefer(
    read: Option<&Read>,
    (name, packages): (&str, &[Package]),
    names: &Names,
    update: Option<&Update>,
) -> io::Result<Arc<Prefer>> {
    let held = read.map(|read| match read {
        Read::One(lock) => Read::One(solution_lock(lock, name)),
        Read::Merge(ours, theirs) => Read::Merge(solution_lock(ours, name), solution_lock(theirs, name)),
    });
    let mut prefer = preferences(held.as_ref(), names, update, None)?;
    for package in packages {
        if let Some((name, _, source)) = identity_of(&package.identity) {
            prefer.insert(source, names.intern(&name)?, package.version.clone());
        }
    }
    Ok(Arc::new(prefer))
}

/// The preferences of a resolve: each version and each edge of the lock, of both sides of a merge. With `None`,
/// `request` names no edge of a member. `update` drops each version of the packages that it names, and each edge to
/// them, or each version and each edge when it names none. With `--precise`, it drops the bucket of the version, and
/// pins that version, or gives the git source of the package that revision. A `pinned` record stays pinned until
/// `sr update` names its package. A git source keeps its revision until `sr update` names one of its packages, and one
/// whose `rev` is a full revision keeps it always.
fn preferences(
    read: Option<&Read>,
    names: &Names,
    update: Option<&Update>,
    request: Option<&ResolveRequest>,
) -> io::Result<Prefer> {
    let mut prefer = Prefer::default();
    for name in update.map_or(&[][..], |update| &update.names) {
        let symbol = names.intern(name)?;
        prefer.first(symbol);
        if let Some(Precise::Version(version)) = update.and_then(|change| change.precise.as_ref()) {
            prefer.registry_pin = Some((symbol, version.clone()));
        }
    }
    let locks = sides(read);
    let repair = match update.and_then(|u| u.precise.as_ref()) {
        Some(Precise::Advisory(issue)) => {
            let affected = locks
                .iter()
                .flat_map(|lock| lock.records())
                .filter(|p| issue.matches_record(p))
                .map(|p| p.version.clone())
                .collect::<std::collections::BTreeSet<_>>();
            Some((names.intern(&issue.package)?, Arc::clone(issue), affected))
        }
        _ => None,
    };
    let mut moved = FastSet::default();
    let relaxes = |name: &str, bucket: Bucket, source: &Source| {
        let named = update.is_some_and(|update| update.names.iter().any(|held| held == name));
        if let Some((_, issue, versions)) = &repair {
            return issue.package == name
                && source.is_crates_io()
                && versions.iter().any(|v| v.compat_bucket() == bucket);
        }
        match update {
            None => false,
            Some(Update {
                precise: Some(Precise::Version(precise)),
                ..
            }) => named && precise.compat_bucket() == bucket,
            Some(update) => named || update.names.is_empty(),
        }
    };
    for lock in &locks {
        for package in &lock.packages {
            let Some((name, bucket, source)) = identity_of(&package.identity) else {
                continue;
            };
            let from = (source, names.intern(&name)?, bucket);
            for (name, bucket, source) in package.deps.iter().filter_map(|dep| identity_of(dep)) {
                if !relaxes(&name, bucket, &source) {
                    prefer.bind(Some(from.clone()), (source, names.intern(&name)?, bucket), None);
                }
            }
        }
        // A requirement of a member keeps the bucket of each record that its member binds and that it takes.
        let records = Records::of(&lock.packages);
        for requirement in request.map_or(&[][..], |request| &request.requirements) {
            let Target::External(written) = &requirement.dep.target else {
                continue;
            };
            let names = names.read();
            let member = request.map(|request| names.text(request.roots[requirement.member as usize].name));
            let Some(member) = lock.members.iter().find(|held| Some(&*held.name) == member) else {
                continue;
            };
            for (at, bucket, source) in records.named(&lock.packages, names.text(written.name)) {
                let record = &lock.packages[at];
                let bound = member.deps.contains(&record.identity) && takes(written.version.as_ref(), record);
                if bound && *source == written.source && !relaxes(lock::name_of(&record.identity), bucket, source) {
                    prefer.bind(None, (source.clone(), written.name, bucket), written.version.clone());
                }
            }
        }
    }
    for package in locks.into_iter().flat_map(|lock| &lock.packages) {
        let Some((name, bucket, source)) = identity_of(&package.identity) else {
            continue;
        };
        let named = update.is_some_and(|update| update.names.contains(&name));
        let relaxed = relaxes(&name, bucket, &source);
        let symbol = names.intern(&name)?;
        // A trusted publish of the lock bounds each higher version, also of a package that `sr update` names.
        if let Some(publisher) = (package.publisher.as_ref())
            .filter(|publisher| Publisher::read(publisher).is_some_and(|publisher| publisher.origin().is_some()))
        {
            prefer.published(source.clone(), symbol, package.version.clone(), publisher.clone());
        }
        if let Some(Precise::Version(precise)) = update.and_then(|update| update.precise.as_ref())
            && named
        {
            prefer.pin(source.clone(), symbol, precise.clone());
        } else if package.pinned && !named {
            prefer.pin(source.clone(), symbol, package.version.clone());
        }
        if let (Source::Git { reference, .. }, Some(revision)) = (&source, package.revision.as_deref())
            && let Some(revision) = Revision::parse(revision)
        {
            let written = matches!(reference, GitRef::Rev(rev) if Revision::of_hex(rev).is_some());
            match relaxed && !written {
                true => drop(moved.insert(source.clone())),
                false => prefer.revision(source.clone(), revision),
            }
        }
        if !relaxed {
            prefer.insert(source, symbol, package.version.clone());
        }
    }
    let pinned = update.and_then(|update| match update.precise {
        Some(Precise::Revision(revision)) => Some(revision),
        _ => None,
    });
    for source in moved {
        match pinned {
            Some(revision) => prefer.revision(source, revision),
            None => prefer.forget_revision(&source),
        }
    }
    prefer.repair = repair;
    Ok(prefer)
}

/// The moves of `new` from the lock `read`, and whether `read` is the translation of a `Cargo.lock`. The moves of a
/// translation name each of its records, also each one that leaves the lock. A record of another source keeps its
/// place, because `Cargo.lock` gives it no version to keep.
fn moves_of(read: Option<&Read>, new: &Lock) -> (Vec<Move>, bool) {
    let translated = match read {
        Some(Read::One(cargo)) if translated(cargo) => {
            let given = |package: &&Package| match identity_of(&package.identity) {
                Some((_, _, Source::Registry(registry))) => &*registry == CRATES_IO,
                Some((_, _, Source::Git { .. })) => true,
                _ => false,
            };
            let other = new.packages.iter().filter(|package| !given(package));
            Some(Lock {
                packages: cargo.packages.iter().chain(other).cloned().collect(),
                ..Lock::default()
            })
        }
        _ => None,
    };
    let old = translated.as_ref().or(match read {
        Some(Read::One(lock) | Read::Merge(lock, _)) => Some(lock),
        None => None,
    });
    (moves(old, new), translated.is_some())
}

/// SR6008: `option` in a trial, and `moves` of its lock that add a record or move one: Cargo would change
/// `Cargo.lock`. Names each such record. A record that leaves the lock, or a toolchain, changes no record of `Cargo.lock`.
/// `None` with no such move.
fn cargo_locked(moves: Vec<Move>, option: &str) -> Option<Diagnostic> {
    let notes: Vec<String> = (moves.into_iter())
        .filter(|moved| identity_of(&moved.identity).is_some())
        .filter_map(|moved| match (moved.from, moved.to) {
            (Some(from), Some(to)) => Some(format!("moved `{}` {from} to {to}", moved.identity)),
            (None, Some(to)) => Some(format!("added `{}` {to}", moved.identity)),
            (_, None) => None,
        })
        .collect();
    let error = Diagnostic::error(
        "SR6008",
        format!("`Cargo.lock` needs a change, and `{option}` forbids it"),
    );
    (!notes.is_empty()).then(|| {
        (notes.into_iter()).fold(error, Diagnostic::note).help(format!(
            "update `Cargo.lock` with Cargo, or run the command without `{option}`"
        ))
    })
}

/// Whether the completed trial lock keeps the package versions of the translated Cargo lock.
/// An unlocked trial can move a version while the Cargo lock stays at its old version.
pub(crate) fn keeps_cargo_lock(file: &str, cargo: &[u8], completed: &[u8]) -> Result<bool, Failure> {
    if cargo == completed {
        return Ok(true);
    }
    let read = |bytes: &[u8]| lock::read(bytes).map_err(|error| vec![unreadable(file, bytes, &error)]);
    let Read::One(completed) = read(completed)? else {
        return Ok(false);
    };
    // An unlocked trial can drop a dependency and lose Cargo's selection when the manifest restores it.
    // Start from the translation for a removed package too. Toolchain records belong only to the trial.
    let (changes, _) = moves_of(Some(&read(cargo)?), &completed);
    Ok(!changes.iter().any(|change| identity_of(&change.identity).is_some()))
}

/// Each record that differs between `old` and `new`: the build toolchain, then each package by identity.
fn moves(old: Option<&Lock>, new: &Lock) -> Vec<Move> {
    let held = old.map_or(&[][..], |lock| &lock.packages);
    let (held_records, new_records) = (Records::of(held), Records::of(&new.packages));
    let version = |packages: &[Package], records: &Records, identity: &str| {
        (records.find(packages, identity)).map(|at| packages[at].version.clone())
    };
    let mut identities: Vec<&str> = (held.iter().chain(&new.packages))
        .map(|package| package.identity.as_str())
        .collect();
    identities.sort_unstable();
    identities.dedup();
    let (from, to) = (old.and_then(|lock| lock.build.as_deref()), new.build.as_deref());
    let moved = |identity: &str, (from, to): (Option<&lock::Toolchain>, Option<&lock::Toolchain>)| {
        (from != to).then(|| Move {
            identity: identity.to_owned(),
            from: from.map(lock::Toolchain::dated),
            to: to.map(lock::Toolchain::dated),
            held: None,
            cause: Vec::new(),
        })
    };
    let toolchain = moved("toolchain build", (from, to));
    let nightly = (old.and_then(|lock| lock.nightly.as_deref()), new.nightly.as_deref());
    let toolchain = toolchain.into_iter().chain(moved("toolchain nightly", nightly));
    let held_msrv = old.map_or(&[][..], |lock| &lock.msrv);
    let minimums = (held_msrv.iter().filter(|minimum| !new.msrv.contains(minimum)))
        .map(|minimum| (Some(minimum), None))
        .chain(
            new.msrv
                .iter()
                .filter(|minimum| !held_msrv.contains(minimum))
                .map(|minimum| (None, Some(minimum))),
        )
        .map(|(from, to)| Move {
            identity: "toolchain msrv".to_owned(),
            from: from.map(lock::Toolchain::dated),
            to: to.map(lock::Toolchain::dated),
            held: None,
            cause: Vec::new(),
        });
    let toolchain = toolchain.into_iter().chain(minimums);
    let packages = identities.into_iter().filter_map(|identity| {
        let (from, to) = (
            version(held, &held_records, identity),
            version(&new.packages, &new_records, identity),
        );
        (from != to).then(|| Move {
            identity: identity.to_owned(),
            from,
            to,
            held: None,
            cause: Vec::new(),
        })
    });
    toolchain.chain(packages).collect()
}

/// The identity of a record: `<name> <bucket>`, then the [`source_suffix`] of its source.
pub(crate) fn identity(source: &Source, name: &str, bucket: Bucket) -> String {
    format!("{name} {bucket}{}", source_suffix(source))
}

/// The text of `source` after a package: none for `crates-io`, else ` (registry <name>)`, ` (path <dir>)`, or
/// ` (git <url> <rev|tag|branch> <value>)`.
pub(crate) fn source_suffix(source: &Source) -> String {
    match source {
        Source::Registry(registry) if &**registry == CRATES_IO => String::new(),
        Source::Registry(registry) => format!(" (registry {registry})"),
        Source::Path(dir) => format!(" (path {})", if dir.is_empty() { "." } else { dir }),
        Source::Git { url, reference } => {
            let (kind, value) = match reference {
                GitRef::Rev(value) => ("rev", value),
                GitRef::Tag(value) => ("tag", value),
                GitRef::Branch(value) => ("branch", value),
            };
            format!(" (git {url} {kind} {value})")
        }
    }
}

/// The name, bucket, and source of an identity. `None` for text that [`identity`] does not write.
pub(crate) fn identity_of(text: &str) -> Option<(String, Bucket, Source)> {
    let name = lock::name_of(text);
    let rest = text.strip_prefix(name)?.strip_prefix(' ')?;
    let (bucket, source) = match rest.split_once(" (") {
        Some((bucket, source)) => (bucket, Some(source.strip_suffix(')')?)),
        None => (rest, None),
    };
    let bucket = Bucket::parse(bucket)?;
    let source = match source {
        None => Source::Registry(CRATES_IO.into()),
        Some(source) => match source.split_once(' ')? {
            ("registry", registry) => Source::Registry(registry.into()),
            ("path", ".") => Source::Path(String::new()),
            ("path", dir) => Source::Path(dir.to_owned()),
            ("git", rest) => {
                let (url, reference) = rest.split_once(' ')?;
                let reference = match reference.split_once(' ')? {
                    ("rev", value) => GitRef::Rev(value.to_owned()),
                    ("tag", value) => GitRef::Tag(value.to_owned()),
                    ("branch", value) => GitRef::Branch(value.to_owned()),
                    _ => return None,
                };
                Source::Git {
                    url: url.to_owned(),
                    reference,
                }
            }
            _ => return None,
        },
    };
    Some((name.to_owned(), bucket, source))
}

/// The requirements of a path package: each edge outside its dev table, with the key path of its table and name.
fn path_requires(deps: &[Dep], names: &Interner) -> Vec<String> {
    let mut lines: Vec<String> = (deps.iter())
        .filter(|dep| dep.class != DepClass::Test && matches!(dep.target, Target::External(_)))
        .map(|dep| {
            let table = if dep.class == DepClass::Build {
                "build-deps"
            } else {
                "deps"
            };
            requirement_line(&format!("{table}.{}", names.text(dep.name)), dep, names)
        })
        .collect();
    lines.sort();
    lines
}

/// One requirement's inline table. Gives its key path, then non-default values, in manifest form and order.
fn requirement_line(key: &str, dep: &Dep, names: &Interner) -> String {
    let mut parts = vec![format!("key = {}", toml::quote(key))];
    written_parts(dep, names, &mut parts);
    use_parts(dep, names, &mut parts);
    format!("{{ {} }}", parts.join(", "))
}

/// The keys of the requirement of `dep`, as its table writes them: the package of a renamed entry, the version, and the
/// source.
fn written_parts(dep: &Dep, names: &Interner, parts: &mut Vec<String>) {
    if let Target::External(written) = &dep.target {
        if written.name != dep.name {
            parts.push(format!("package = {}", toml::quote(names.text(written.name))));
        }
        if let Some(version) = &written.version {
            parts.push(format!("version = {}", toml::quote(&version.to_string())));
        }
        source_parts(&written.source, parts);
    }
}

/// The keys of the use of `dep` that differ from their defaults: its features, flags, condition, cfgs, and artifacts.
fn use_parts(dep: &Dep, names: &Interner, parts: &mut Vec<String>) {
    let spec = dep.spec();
    let listed = |items: &[Sym]| listed(items, names);
    if !spec.features.is_empty() {
        parts.push(format!("features = {}", listed(&spec.features)));
    }
    for (on, text) in [
        (!spec.default_features, "default-features = false"),
        (spec.optional, "optional = true"),
        (spec.public, "public = true"),
    ] {
        if on {
            parts.push(text.to_owned());
        }
    }
    if let Some(when) = spec.target_key() {
        parts.push(format!("when = {}", toml::quote(when)));
    }
    if !spec.cfg.is_empty() {
        parts.push(format!("cfg = {}", listed(&spec.cfg)));
    }
    if let Some(artifact) = &spec.artifact {
        let kinds: Vec<String> = (artifact.kinds.iter())
            .map(|(kind, name)| match name {
                Some(name) => toml::quote(&format!("{}:{}", kind.as_str(), names.text(*name))),
                None => toml::quote(kind.as_str()),
            })
            .collect();
        parts.push(format!("artifact = [{}]", kinds.join(", ")));
        if let Some(target) = artifact.target {
            parts.push(format!("target = {}", toml::quote(names.text(target))));
        }
        if artifact.lib {
            parts.push("lib = true".to_owned());
        }
    }
}

/// The names of `items` as an inline array of strings.
fn listed(items: &[Sym], names: &Interner) -> String {
    toml::string_array(items.iter().map(|item| names.text(*item)))
}

/// The source keys of the manifest for `source`. `crates-io` has none.
fn source_parts(source: &Source, parts: &mut Vec<String>) {
    match source {
        Source::Registry(registry) if &**registry == CRATES_IO => {}
        Source::Registry(registry) => parts.push(format!("registry = {}", toml::quote(registry))),
        Source::Path(dir) => parts.push(format!(
            "path = {}",
            toml::quote(if dir.is_empty() { "." } else { dir })
        )),
        Source::Git { url, reference } => {
            parts.push(format!("git = {}", toml::quote(url)));
            parts.push(match reference {
                GitRef::Rev(value) => format!("rev = {}", toml::quote(value)),
                GitRef::Tag(value) => format!("tag = {}", toml::quote(value)),
                GitRef::Branch(value) => format!("branch = {}", toml::quote(value)),
            });
        }
    }
}

/// The inline table of a root patch.
fn patched(patch: &Patch) -> String {
    let mut parts = Vec::new();
    for (field, value) in [
        ("domain", patch.domain.as_ref()),
        ("from", patch.from.as_ref()),
        ("package", patch.alias.as_ref().map(|_| &patch.name)),
    ] {
        if let Some(value) = value {
            parts.push(format!("{field} = {}", toml::quote(value)));
        }
    }
    if let Some(version) = &patch.version {
        parts.push(format!("version = {}", toml::quote(&version.to_string())));
    }
    source_parts(&patch.source, &mut parts);
    if let Source::Registry(registry) = &patch.source
        && &**registry == CRATES_IO
    {
        parts.push(format!("registry = {}", toml::quote(registry)));
    }
    format!("{{ {} }}", parts.join(", "))
}

/// The inline table of a `[policy.allow]` entry, without its reason, which changes no answer.
pub(crate) fn allowance(entry: &Allowance) -> String {
    let mut parts = vec![format!("rule = {}", toml::quote(entry.rule))];
    parts.push(match &entry.scope {
        Scope::Package(name) => format!("package = {}", toml::quote(name)),
        Scope::Registry(name) => format!("registry = {}", toml::quote(name)),
    });
    if !entry.buckets.is_empty() {
        let buckets: Vec<String> = entry
            .buckets
            .iter()
            .map(|bucket| toml::quote(&bucket.to_string()))
            .collect();
        parts.push(format!("buckets = [{}]", buckets.join(", ")));
    }
    if let Some(expires) = entry.expires {
        let date = Date::from_unix_days(expires.div_euclid(86_400));
        parts.push(format!("expires = {:04}-{:02}-{:02}", date.year, date.month, date.day));
    }
    format!("{{ {} }}", parts.join(", "))
}

/// A publish age in seconds, in the largest unit of the manifest that divides it, or `"0"` when off.
fn age(seconds: u64) -> String {
    const UNITS: [(u64, &str); 4] = [(604_800, "week"), (86_400, "day"), (3_600, "hour"), (60, "minute")];
    if seconds == 0 {
        return "0".to_owned();
    }
    let (size, unit) = (UNITS.iter())
        .find(|(size, _)| seconds.is_multiple_of(*size))
        .copied()
        .unwrap_or((1, "second"));
    let count = seconds / size;
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// Replaces the lock file `path` with `text`, only while it holds the bytes of digest `seen`.
/// With a store, the crash-released lock of the workspace in `state` covers the check and the rename. A file that
/// another process changed to `text` is the commit: two builds of one workspace at once resolve the same lock.
fn commit(
    path: PathBuf,
    seen: Option<B3>,
    text: String,
    state: Option<&Path>,
    intent: Option<(PathBuf, Arc<crate::sys::fs::Lock>)>,
) -> io::Result<PathBuf> {
    let edit = Edit {
        path,
        base: seen,
        bytes: Some(text.into_bytes()),
    };
    let edits = std::slice::from_ref(&edit);
    let published = if let Some((marker, _lease)) = intent {
        let dir = marker.parent().expect("a lockfile intent belongs to its journal");
        std::fs::create_dir_all(dir)?;
        std::fs::write(&marker, [])?;
        let dirs = [
            dir.to_path_buf(),
            dir.parent().expect("a journal has a state directory").to_path_buf(),
        ];
        crate::sys::fs::apply_ordered(edits, state, (&[marker], &dirs))
    } else {
        crate::sys::fs::apply(edits, state)
    };
    match published {
        Err((_, error))
            if error.kind() == io::ErrorKind::AlreadyExists
                && crate::sys::fs::digest(&edit.path).ok() == edit.bytes.as_deref().map(B3::of) =>
        {
            Ok(edit.path)
        }
        applied => applied.map(|()| edit.path).map_err(|(_, error)| error),
    }
}

/// SR6007: a lock file that does not read. subrosa writes nothing over it, and the help keeps each version that it locks.
fn unreadable(file: &str, bytes: &[u8], error: &lock::Error) -> Diagnostic {
    let text = String::from_utf8_lossy(bytes);
    let unreadable = Diagnostic::error("SR6007", format!("`{file}` is not a valid lock: {}", error.message))
        .with_source(file, text.as_ref())
        .label(error.span.clone(), "here")
        .help(format!("fix the marked text, or restore `{file}` from version control"));
    match file {
        crate::LOCK => {
            unreadable.note("a resolve with no `subrosa.lock` chooses each version again, so versions can move")
        }
        _ => unreadable,
    }
}

/// Adds to `changed` each line of `new` that `old` lacks, and each line of `old` that `new` lacks, under `what`.
fn differ(changed: &mut Vec<String>, what: &str, new: &[String], old: &[String]) {
    changed.extend(
        new.iter()
            .filter(|line| !old.contains(line))
            .map(|line| format!("{what}: {line}")),
    );
    changed.extend(
        (old.iter())
            .filter(|line| !new.contains(line))
            .map(|line| format!("{what}: no longer {line}")),
    );
}

/// SR6008: a lock that needs a change, which `option` forbids. Names each input that changed.
fn stale((file, option): (&str, &str), read: Option<&Read>, inputs: &Lock) -> Diagnostic {
    let error = Diagnostic::error("SR6008", format!("`{file}` needs a change, and `{option}` forbids it"));
    let error = (changed(file, read, inputs).into_iter()).fold(error, Diagnostic::note);
    match option {
        "--set" => error.help("run `sr lock` without `--set`, and write a key that changes the lock in `subrosa.toml`"),
        _ => error.help("run `sr lock`, then commit the lock"),
    }
}

/// Notes differences between lock `file`'s `read` inputs and `inputs`. Names a missing or conflicted lock, changed
/// tables, members, and lines, or otherwise a path package.
fn changed(file: &str, read: Option<&Read>, inputs: &Lock) -> Vec<String> {
    let lock = match read {
        None => return vec![format!("`{file}` does not exist")],
        Some(Read::Merge(..)) => return vec![format!("`{file}` has merge conflicts")],
        Some(Read::One(lock)) => lock,
    };
    let mut changed = Vec::new();
    if lock.build != inputs.build {
        changed.push("the build toolchain".to_owned());
    }
    if lock.nightly != inputs.nightly {
        changed.push("the toolchain of the `nightly` role".to_owned());
    }
    for minimum in inputs.msrv.iter().filter(|minimum| !lock.msrv.contains(minimum)) {
        changed.push(format!("the toolchain of `rust-version` {}", minimum.release));
    }
    for minimum in lock.msrv.iter().filter(|minimum| !inputs.msrv.contains(minimum)) {
        changed.push(format!("no longer the toolchain of `rust-version` {}", minimum.release));
    }
    let what = "the members that a `rust-version` reaches";
    let names = |lock| {
        reaches(lock)
            .into_iter()
            .map(|(solution, member)| format!("{solution} {member}"))
            .collect::<Vec<_>>()
    };
    differ(&mut changed, what, &names(inputs), &names(lock));
    if lock.options != inputs.options {
        changed.push("`[options]`".to_owned());
    }
    if lock.patch != inputs.patch {
        changed.push("`[patch]`".to_owned());
    }
    differ(&mut changed, "`[shared]`", &inputs.shared, &lock.shared);
    let lines = |member: &Member| -> Vec<String> {
        let bound = member.rust_version.iter().map(|bound| format!("rust-version {bound}"));
        member.lines().cloned().chain(bound).collect()
    };
    let locked: FastMap<&str, &Member> = (lock.members.iter())
        .map(|member| (member.name.as_str(), member))
        .collect();
    for member in &inputs.members {
        match locked.get(member.name.as_str()) {
            None => changed.push(format!("the new member `{}`", member.name)),
            Some(&locked) => differ(
                &mut changed,
                &format!("`{}`", member.name),
                &lines(member),
                &lines(locked),
            ),
        }
    }
    let current: FastSet<&str> = (inputs.members.iter()).map(|member| member.name.as_str()).collect();
    for member in (lock.members.iter()).filter(|locked| !current.contains(locked.name.as_str())) {
        changed.push(format!("the removed member `{}`", member.name));
    }
    if changed.is_empty() {
        changed.push("a path package".to_owned());
    }
    changed.into_iter().map(|change| format!("changed: {change}")).collect()
}

/// SR6009: a lock that cannot be written.
fn unwritten(file: &str, error: &io::Error) -> Diagnostic {
    Diagnostic::error("SR6009", format!("cannot write `{file}`: {error}")).help("run the command again")
}

// Each field in the order of the struct, so a size probe stops at its limit, and the engine charges each allocation.
persist!(Lock {
    options,
    patch,
    patch_use,
    build,
    nightly,
    msrv,
    shared,
    members,
    packages,
    solutions,
    bindings,
    binds,
    tools
});

persist!(lock::Tool {
    name,
    requirement,
    root,
    packages
});

persist!(Options {
    duplicates,
    min_publish_age,
    targets,
    allow,
    registries
});

persist!(lock::Toolchain {
    channel,
    release,
    date,
    commit,
    manifest
});

persist!(Member {
    name,
    dir,
    links,
    rust_version,
    requires,
    deps,
    binds
});

persist!(lock::Bind { version, record });

persist!(Package {
    identity,
    version,
    pinned,
    revision,
    dir,
    checksum,
    publisher,
    targets,
    requires,
    deps,
    binds
});
