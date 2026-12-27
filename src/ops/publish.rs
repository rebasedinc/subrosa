//! `sr publish`: the steps of `sr package`, then the publish of each archive to its registry, a member
//! before each member that depends on it.

use std::{path::Path, time::Duration};

use super::{
    package::{self, Packages},
    query::{Answer, Request, Session},
};
use crate::{
    diagnostic::Diagnostic,
    project::{self, Load, Root, config},
    source::{Api, Archive, Listed, Origins, Sent},
    store::{Publication, Step, Store},
    sys::rt,
};

/// The default of the machine key `publish-wait`.
const WAIT: Duration = Duration::from_secs(60);

/// What `sr publish` asks.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    /// The packages, the registry, and `--no-verify`, as `sr package` takes them.
    pub package: package::Wanted,
    /// `--token`: the token of the registry for this command.
    pub token: Option<String>,
}

/// What `sr publish` did.
#[derive(Debug)]
pub struct Publishes {
    /// What the steps of `sr package` did. A publish follows only archives that each step wrote.
    pub packages: Packages,
    /// The publish of each archive, in the order of the sends.
    pub published: Vec<Published>,
    /// The error that stopped the publish, after each archive of `published`.
    pub errors: Vec<Diagnostic>,
    /// SR7015 for each token of trusted publishing that its registry did not revoke.
    pub warnings: Vec<Diagnostic>,
}

/// The publish of one archive.
#[derive(Debug)]
pub struct Published {
    /// The name of the package.
    pub name: String,
    /// Its version.
    pub version: String,
    /// The registry.
    pub registry: String,
    /// The SHA-256 of the archive in hex. When the registry listed the version before the send, that of its archive.
    pub sha256: String,
    /// The outcome.
    pub outcome: Outcome,
    /// The time from the end of the send until the index listed the version, once it did.
    pub indexed: Option<Duration>,
    /// Each warning of the answer of the registry, as it wrote it.
    pub warned: Vec<String>,
    /// SR7013 for each warning of the registry, and SR7012 for an index that did not list the version in time.
    pub warnings: Vec<Diagnostic>,
}

/// The outcome of the publish of one archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The registry holds the archive.
    Published,
    /// The registry listed the version before the send, so no send went out.
    Present,
    /// No answer proved the outcome, and the index did not list the version in time (SR7011).
    Unknown,
}

impl Outcome {
    /// The name of the outcome, as the `publish` record gives it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Present => "present",
            Self::Unknown => "unknown",
        }
    }
}

/// `sr publish`: the steps of `sr package`, then the four steps of the publish of each archive: read the
/// index, send once, prove an uncertain end from the index, and wait for the index. SR5001 when no store is configured.
pub async fn publish(runtime: &rt::Context, request: &Request<'_>, wanted: &Wanted) -> Answer<Publishes> {
    Session::stored(runtime, request, "publish", async |session, root, store| {
        let start = session.start_dir().to_path_buf();
        session.lend_resolves(request.locked);
        published(session, runtime, request, (root, &start), (wanted, store)).await
    })
    .await
}

/// The run of [`publish`] for the project at `root`, from the directory `start`.
async fn published(
    session: &mut Session,
    runtime: &rt::Context,
    request: &Request<'_>,
    (root, start): (&Root, &Path),
    (wanted, store): (&Wanted, std::path::PathBuf),
) -> Result<Publishes, Vec<Diagnostic>> {
    let packages = package::packaged(
        session,
        runtime,
        request,
        (root, start),
        (&wanted.package, store.clone(), wanted.token.as_deref()),
    )
    .await?;
    let ready = !packages.archives.is_empty() && packages.archives.iter().all(|(_, file)| file.is_some());
    let mut publishes = Publishes {
        packages,
        published: Vec::new(),
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    if !ready {
        return Ok(publishes);
    }
    let wait = wait(session, runtime).await?;
    let outline = session.engine.get::<Load>(runtime, root).await?;
    let order = order(session, runtime, root, &publishes.packages.archives).await?;
    let Some(origins) = session.engine.reclaim::<Origins>() else {
        return Err(vec![Diagnostic::error(
            "SR9001",
            "internal error: the command has no client of the network",
        )]);
    };
    let held = Store::new(store);
    let registries = &outline.settings.registries;
    let sent = sends(
        runtime,
        &origins,
        (&held, registries),
        (wanted, wait),
        (&order, &mut publishes),
    )
    .await;
    publishes.warnings = origins.credentials.revoke(&origins.net).await;
    session.engine.lend(origins);
    sent.map(|()| publishes)
}

/// The publish of each archive of `publishes` in the order `order`, through the store `held`, to the registries of
/// the root `[registries]` of `registries`. The first error ends the sends.
async fn sends(
    runtime: &rt::Context,
    origins: &Origins,
    (held, registries): (&Store, &[(String, String)]),
    (wanted, wait): (&Wanted, Duration),
    (order, publishes): (&[usize], &mut Publishes),
) -> Result<(), Vec<Diagnostic>> {
    let mut apis: Vec<Api> = Vec::new();
    for &at in order {
        let archive = &publishes.packages.archives[at].0;
        let api = match apis.iter().position(|api| api.home.registry == archive.registry) {
            Some(known) => &apis[known],
            None => {
                if let Some(token) = &wanted.token {
                    origins.credentials.give(&archive.registry, token.clone());
                }
                let api = Api::of(runtime, origins, registries, &archive.registry).await;
                apis.push(api.map_err(|error| vec![error])?);
                &apis[apis.len() - 1]
            }
        };
        let asked = at < publishes.packages.asked;
        match one(runtime, origins, (api, held), (archive, asked), wait).await {
            Ok(published) => publishes.published.push(published),
            Err((published, errors)) => {
                publishes.published.extend(published.map(|published| *published));
                publishes.errors = errors;
                break;
            }
        }
    }
    Ok(())
}

/// The publish of `archive` to its registry, whose API is `api`, through the store `held`, with the four steps of
/// a publish. `asked` says whether a package of the request has the archive: a member that the request depends on,
/// and that the registry lists at its version, stays as the registry holds it. So does a package whose files the archive
/// of the registry holds, from an earlier commit ([`Api::holds`]). On an error, gives the publish of the archive when its
/// outcome is known, and the error.
async fn one(
    runtime: &rt::Context,
    origins: &Origins,
    (api, held): (&Api, &Store),
    (archive, asked): (&Archive, bool),
    wait: Duration,
) -> Result<Published, (Option<Box<Published>>, Vec<Diagnostic>)> {
    let failed = |error: Diagnostic| (None, vec![error]);
    let sha256 = archive.sha256.hex().digits(64).to_owned();
    let mut published = Published {
        name: archive.name.clone(),
        version: archive.version.clone(),
        registry: archive.registry.clone(),
        sha256: sha256.clone(),
        outcome: Outcome::Present,
        indexed: None,
        warned: Vec::new(),
        warnings: Vec::new(),
    };
    // Step 1: the index, read past each cache.
    let listed = api.home.listed(&origins.net, &archive.name).await.map_err(failed)?;
    let lists =
        |listed: &Listed| (listed.iter()).any(|(version, sum, _)| *version == archive.version && *sum == sha256);
    if let Some((_, sum, _)) = (listed.iter()).find(|(version, ..)| *version == archive.version) {
        let same = match *sum == sha256 || !asked {
            true => Ok(true),
            false => {
                let blob = held.blob_path(&archive.blob);
                api.holds((runtime, &origins.net), (archive, blob), sum).await
            }
        };
        if !matches!(same, Ok(true)) {
            let mut error = Diagnostic::error(
                "SR7009",
                format!(
                    "the registry `{}` holds `{} {}` with other bytes",
                    archive.registry, archive.name, archive.version
                ),
            )
            .note(format!("it lists the checksum {sum}, and this archive has {sha256}"));
            if let Err(cause) = same {
                error = error.note(format!("subrosa cannot compare the files: {}", cause.message));
            }
            return Err(failed(error.help(
                "a version number holds one archive forever: raise the version, then publish again",
            )));
        }
        published.sha256.clone_from(sum);
        step(runtime, held, archive, (Step::Present, None))
            .await
            .map_err(failed)?;
        return Ok(published);
    }
    step(runtime, held, archive, (Step::Checked, None))
        .await
        .map_err(failed)?;
    // Step 2: the send, once.
    let blob = held.blob_path(&archive.blob);
    let expected = archive.length;
    let file = runtime
        .blocking(0, move || {
            let file = std::fs::File::open(blob)?;
            if file.metadata()?.len() != expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the stored archive size differs from its record",
                ));
            }
            Ok(file)
        })
        .await
        .map_err(|error| failed(crate::exec::store_error(&error)))?;
    let identity = (&*archive.name, &*archive.version, &*sha256);
    let sent = api
        .send(runtime, origins, identity, (&archive.metadata, file, expected))
        .await
        .map_err(failed)?;
    // Step 3: the outcome, and step 4: the index.
    match sent {
        Sent::Published(warnings) => {
            published.outcome = Outcome::Published;
            published.warnings = (warnings.iter())
                .map(|warning| {
                    Diagnostic::warning(
                        "SR7013",
                        format!("the registry `{}` warns: {warning}", archive.registry),
                    )
                })
                .collect();
            published.warned = warnings;
            if !wait.is_zero() {
                published.indexed = api.home.indexed(&origins.net, &archive.name, wait, lists).await;
                if published.indexed.is_none() {
                    published.warnings.push(late(archive, wait));
                }
            }
        }
        Sent::Refused(error) | Sent::Unsent(error) => return Err(failed(error)),
        Sent::Uncertain(cause) => {
            step(runtime, held, archive, (Step::Sent, None)).await.map_err(failed)?;
            let indexed = api.home.indexed(&origins.net, &archive.name, wait, lists).await;
            let Some(indexed) = indexed else {
                published.outcome = Outcome::Unknown;
                step(runtime, held, archive, (Step::Unknown, None))
                    .await
                    .map_err(failed)?;
                let error = Diagnostic::error(
                    "SR7011",
                    format!(
                        "the outcome of the publish of `{} {}` to `{}` is unknown",
                        archive.name, archive.version, archive.registry
                    ),
                )
                .note(cause)
                .note(format!("the index did not list the version in {}", seconds(wait)))
                .help("run `sr publish` again: it checks the index first, so it never publishes twice");
                return Err((Some(Box::new(published)), vec![error]));
            };
            published.outcome = Outcome::Published;
            published.indexed = Some(indexed);
        }
    }
    let millis = published
        .indexed
        .map(|indexed| u64::try_from(indexed.as_millis()).unwrap_or(u64::MAX));
    step(runtime, held, archive, (Step::Published, millis))
        .await
        .map_err(failed)?;
    Ok(published)
}

/// SR7012: the index of the registry of `archive` did not list its version in `wait`.
fn late(archive: &Archive, wait: Duration) -> Diagnostic {
    Diagnostic::warning(
        "SR7012",
        format!(
            "the index of `{}` does not list `{} {}` after {}",
            archive.registry,
            archive.name,
            archive.version,
            seconds(wait)
        ),
    )
    .note("the registry holds the archive, and its index can list it later")
    .help("raise the machine key `publish-wait` to wait longer")
}

/// `wait` in whole seconds, as the machine key `publish-wait` writes it.
fn seconds(wait: Duration) -> String {
    format!("{}s", wait.as_secs())
}

/// Writes the step `step` of the publish of `archive` into its receipt in `held`,
/// with the milliseconds until the index listed it. The receipt keeps the publish to each other registry.
///
/// # Errors
///
/// SR5013 when the store holds no receipt of the archive, or the write fails.
async fn step(
    runtime: &rt::Context,
    held: &Store,
    archive: &Archive,
    (step, indexed): (Step, Option<u64>),
) -> Result<(), Diagnostic> {
    let (store, name, version) = (held.clone(), archive.name.clone(), archive.version.clone());
    let (sha256, registry) = (archive.sha256, archive.registry.clone());
    let written = runtime
        .blocking(0, move || -> std::io::Result<()> {
            let mut receipt = (store.read_package_receipt((&name, &version), &sha256))
                .ok_or_else(|| std::io::Error::other("the store holds no receipt of the archive"))?;
            let publication = Publication {
                registry,
                step,
                indexed,
            };
            match (receipt.publications.iter_mut()).find(|known| known.registry == publication.registry) {
                Some(known) => *known = publication,
                None => receipt.publications.push(publication),
            }
            store.package_receipt((&name, &version), &receipt).map(drop)
        })
        .await;
    written.map_err(|error| {
        let message = format!(
            "cannot write the receipt of `{} {}`: {error}",
            archive.name, archive.version
        );
        Diagnostic::error("SR5013", message)
    })
}

/// The machine key `publish-wait`: a whole number of seconds and `s`.
///
/// # Errors
///
/// SR1016 for another value.
async fn wait(session: &mut Session, runtime: &rt::Context) -> Result<Duration, Vec<Diagnostic>> {
    let value = (session.engine)
        .get::<config::Machine>(runtime, &"publish-wait".to_owned())
        .await?;
    let Some(value) = value.as_deref() else {
        return Ok(WAIT);
    };
    match value.strip_suffix('s').map(str::parse::<u64>) {
        Some(Ok(seconds)) => Ok(Duration::from_secs(seconds)),
        _ => {
            let message =
                format!("`publish-wait` takes a whole number of seconds and `s`, such as `60s`, not `{value}`");
            Err(vec![Diagnostic::error("SR1016", message)])
        }
    }
}

/// The order of the publish of `archives`: a member before each member whose published form names it,
/// else in the order of `archives`.
async fn order(
    session: &mut Session,
    runtime: &rt::Context,
    root: &Root,
    archives: &[(crate::engine::Value<Archive>, Option<std::path::PathBuf>)],
) -> Result<Vec<usize>, Vec<Diagnostic>> {
    let facts = session.engine.get::<crate::view::Facts>(runtime, root).await?;
    let Some(view) = crate::view::read::read(&facts) else {
        return Err(vec![Diagnostic::error(
            "SR9001",
            "internal error: the resolved view does not read",
        )]);
    };
    let needs: Vec<Vec<usize>> = (archives.iter())
        .map(|(archive, _)| {
            (crate::view::cargo::needs(&view, &archive.name, &archive.registry).iter())
                .filter_map(|name| archives.iter().position(|(other, _)| other.name == *name))
                .collect()
        })
        .collect();
    let mut order: Vec<usize> = Vec::with_capacity(archives.len());
    while order.len() < archives.len() {
        // The published form keeps no edge of a cycle, so each round takes one archive.
        let next = (0..archives.len())
            .find(|at| !order.contains(at) && needs[*at].iter().all(|needed| order.contains(needed)));
        let Some(next) = next else {
            break;
        };
        order.push(next);
    }
    Ok(order)
}

/// What `sr yank` asks.
#[derive(Clone, Debug, Default)]
pub struct Yank {
    /// The name of the package.
    pub name: String,
    /// The version.
    pub version: String,
    /// `--undo`: take the yank back.
    pub undo: bool,
    /// `--registry`: the registry, in place of the one that the `publish` of a member of the name names.
    pub registry: Option<String>,
    /// `--token`: the token of the registry for this command.
    pub token: Option<String>,
}

/// What `sr yank` did.
#[derive(Debug)]
pub struct Yanked {
    /// The name of the package.
    pub name: String,
    /// Its version.
    pub version: String,
    /// The registry.
    pub registry: String,
    /// Whether the version is yanked now.
    pub yanked: bool,
    /// The time until the index gave the version its new state: zero when the index gave it that state before, and
    /// `None` when it did not in time, or `publish-wait` is `0s`.
    pub indexed: Option<Duration>,
    /// SR7012 for an index that did not give the new state in time.
    pub warnings: Vec<Diagnostic>,
}

/// `sr yank`: the yank of a version, or its undo, then the wait for the index to give the version
/// its new state. The registry is the one that `--registry` names, else the one that the `publish` of a member of the
/// name names, else crates.io. A version that the index gives that state already takes no request. SR7014 for a version
/// that the index does not list.
pub async fn yank(runtime: &rt::Context, request: &Request<'_>, wanted: &Yank) -> Answer<Yanked> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    // A yank needs no project: outside one, only crates.io has an index. A trial is outside a project too.
    let found = (project::find(runtime, &mut session.engine, &start).await.ok()).filter(|root| root.trial.is_none());
    let yanked = yanked(&mut session, runtime, found.as_deref(), wanted).await;
    (session.answer(runtime, found.as_deref(), request.explain, (yanked, Vec::new()))).await
}

/// The run of [`yank`], in the project at `root` when there is one.
async fn yanked(
    session: &mut Session,
    runtime: &rt::Context,
    root: Option<&Root>,
    wanted: &Yank,
) -> Result<Yanked, Vec<Diagnostic>> {
    let (mut registries, mut publish) = (Vec::new(), None);
    if let Some(root) = root {
        registries.clone_from(&session.engine.get::<Load>(runtime, root).await?.settings.registries);
        let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
        let mut member = None;
        for package in &project.packages {
            let package = package.decode()?;
            if member.is_none() && project.names.read().text(package.name) == wanted.name {
                member = Some(package.publish.clone());
            }
        }
        publish = member.flatten();
    }
    let registry = match (&wanted.registry, publish.as_deref()) {
        (Some(named), _) => named.clone(),
        (None, Some([one])) => one.clone(),
        (None, Some(publish @ [_, _, ..])) => {
            let message = format!(
                "`{}` publishes to {} registries, and the command names none",
                wanted.name,
                publish.len()
            );
            return Err(vec![
                Diagnostic::error("SR4010", message).help("name one of them with `--registry`"),
            ]);
        }
        (None, _) => crate::source::CRATES_IO.to_owned(),
    };
    let wait = wait(session, runtime).await?;
    let Some(origins) = session.engine.reclaim::<Origins>() else {
        return Err(vec![Diagnostic::error(
            "SR9001",
            "internal error: the command has no client of the network",
        )]);
    };
    if let Some(token) = &wanted.token {
        origins.credentials.give(&registry, token.clone());
    }
    let changed = change(runtime, &origins, (&registries, &registry), wanted, wait).await;
    session.engine.lend(origins);
    changed.map_err(|error| vec![error])
}

/// The yank of [`yanked`] at `registry`, one of the root `[registries]` of `registries` or crates.io.
async fn change(
    runtime: &rt::Context,
    origins: &Origins,
    (registries, registry): (&[(String, String)], &str),
    wanted: &Yank,
    wait: Duration,
) -> Result<Yanked, Diagnostic> {
    let api = Api::of(runtime, origins, registries, registry).await?;
    let (name, version, yanked) = (&wanted.name, &wanted.version, !wanted.undo);
    let state = |listed: &Listed| {
        (listed.iter())
            .find(|(known, ..)| known == version)
            .map(|(.., yanked)| *yanked)
    };
    let mut done = Yanked {
        name: name.clone(),
        version: version.clone(),
        registry: registry.to_owned(),
        yanked,
        indexed: Some(Duration::ZERO),
        warnings: Vec::new(),
    };
    match state(&api.home.listed(&origins.net, name).await?) {
        None => {
            return Err(Diagnostic::error(
                "SR7014",
                format!("the registry `{registry}` lists no version {version} of `{name}`"),
            ));
        }
        Some(state) if state == yanked => return Ok(done),
        Some(_) => {}
    }
    api.yank(runtime, origins, (name, version), wanted.undo).await?;
    done.indexed = match wait.is_zero() {
        true => None,
        false => {
            api.home
                .indexed(&origins.net, name, wait, |listed| state(listed) == Some(yanked))
                .await
        }
    };
    if done.indexed.is_none() && !wait.is_zero() {
        let what = if yanked { "its yank" } else { "the undo of its yank" };
        done.warnings.push(
            Diagnostic::warning(
                "SR7012",
                format!(
                    "the index of `{registry}` does not give `{name} {version}` {what} after {}",
                    seconds(wait)
                ),
            )
            .note("the registry made the change, and its index can give it later")
            .help("raise the machine key `publish-wait` to wait longer"),
        );
    }
    Ok(done)
}
