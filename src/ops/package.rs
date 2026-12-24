//! `sr package`: the check of the packages of a request, the archive of each one, and its file in
//! `target/package/`.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::query::{Answer, Build, Request, Session, Worker};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{Value, inputs::RealPath},
    exec::{Feed, Packed, Report, Shared},
    format::{semver::Version, toml},
    model::Interner,
    project::{self, CrateKind, Package, Root},
    source::{Archive, Home, Listings, Location, Origins, Packaged, Staged},
    store::{PackageReceipt, Store},
    sys::rt,
    toolchain::{Find, Mode},
    view,
};

/// The most scratch roots of verification that `target/package/` keeps.
const ROOTS: usize = 8;

/// An archive of the command, with its file in `target/package/` once the command writes it.
type Archived = (Value<Archive>, Option<PathBuf>);

/// What `sr package` asks.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    /// The packages that `-p` names. Empty for the member of the working directory, else each member with `publish`.
    pub packages: Vec<String>,
    /// `--list`: the selection alone, with no file in `target/package/`.
    pub list: bool,
    /// Whether the archives build as a consumer gets them: no `--no-verify`.
    pub verify: bool,
    /// The registry that the command names, or `None` for the one that the `publish` of each package names.
    pub registry: Option<String>,
    /// Whether each build names its root in the header of a feed of its own, which GitHub annotations read.
    pub rooted: bool,
}

/// What `sr package` did.
#[derive(Debug)]
pub struct Packages {
    /// The check of the packages (step 1). The archives follow only a check that passed.
    pub check: Build,
    /// Each archive, with its file in `target/package/`, or none with `--list`: the packages of the request, then each
    /// member that they depend on.
    pub archives: Vec<Archived>,
    /// The count of the packages of the request, the first archives.
    pub asked: usize,
    /// SR4014 for each test edge that the published form of an archive leaves out.
    pub warnings: Vec<Diagnostic>,
    /// The build of the archives as a consumer gets them, or `None` with `--no-verify` and `--list`.
    pub verified: Option<Build>,
}

/// `sr package`: the check of the packages of the request and of each publishable member that they depend
/// on, then the archive of each one, and its file in `target/package/`. SR5001 when no store is configured, and SR4010
/// for a named package with no registry. The errors of the archives are those of the query `Packaged`.
pub async fn package(runtime: &rt::Context, request: &Request<'_>, wanted: &Wanted) -> Answer<Packages> {
    Session::stored(runtime, request, "package", async |session, root, store| {
        let start = session.start_dir().to_path_buf();
        session.lend_resolves(request.locked);
        packaged(session, runtime, request, (root, &start), (wanted, store, None)).await
    })
    .await
}

/// The run of [`package`] for the project at `root`, from the directory `start`, in `session`. `token` is that of `sr
/// publish --token`, which reads the index of its registry too.
pub(super) async fn packaged(
    session: &mut Session,
    runtime: &rt::Context,
    request: &Request<'_>,
    (root, start): (&Root, &std::path::Path),
    (wanted, store, token): (&Wanted, PathBuf, Option<&str>),
) -> Result<Packages, Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
    let mut members = Vec::with_capacity(project.packages.len());
    for package in &project.packages {
        members.push(package.decode()?);
    }
    let facts = session.engine.get::<view::Facts>(runtime, root).await?;
    let view = view::read::read(&facts).ok_or_else(view::read::unread)?;
    let (all, asked) = requested(&members, (&project.names.read(), &view), wanted, (root, start))?;
    let plan = crate::plan::Request {
        packages: all.clone(),
        ..crate::plan::Request::default()
    };
    let feed = || wanted.rooted.then(|| Arc::new(Feed::new(true)));
    let check = (session.build(
        runtime,
        request,
        root,
        (&plan, Mode::Check, store.clone()),
        (false, feed(), None),
    ))
    .await?;
    if check.outcome.is_err() || !check.report.failed.is_empty() || check.stale.is_some() {
        return Ok(Packages {
            check,
            archives: Vec::new(),
            asked: 0,
            warnings: Vec::new(),
            verified: None,
        });
    }
    let locked = locked(&members, (&project.names.read(), &view), (&all, wanted));
    let mut listings = listings(session, runtime, root, (&locked, token)).await?;
    // Only the checksum of each selected member's version can change an archive.
    for (_, name, versions) in &mut listings {
        let names = project.names.read();
        let selected = members.iter().find(|package| names.text(package.name) == name);
        let version = selected
            .and_then(|package| package.version.as_deref())
            .map(ToString::to_string);
        versions.retain(|(listed, ..)| version.as_deref() == Some(listed.as_str()));
    }
    let held = Store::new(store.clone());
    let shared = session.operation(&held);
    session.engine.lend(Report {
        operation: Some(Arc::clone(&shared)),
        budget: Some(session.budget),
        ..Default::default()
    });
    let manifest = session
        .engine
        .get::<RealPath>(runtime, &root.dir.join(crate::MANIFEST))
        .await?;
    let real = project::real_of(root, (*manifest).as_deref());
    let mut archives = Vec::with_capacity(all.len());
    for name in all {
        let key = (
            root.clone(),
            (name, wanted.registry.clone(), listings.clone()),
            (
                plan.clone(),
                store.clone(),
                (!wanted.list, u32::from(crate::source::FORMAT)),
            ),
        );
        archives.push((session.engine.get::<Packaged>(runtime, &key).await?, None));
    }
    drop(session.engine.reclaim::<Report>());
    let (verified, toolchain) = match wanted.verify && !wanted.list {
        true => {
            let binaries: Vec<(bool, bool)> = (archives.iter().take(asked))
                .map(|(archive, _)| {
                    let package = members
                        .iter()
                        .find(|package| project.names.read().text(package.name) == archive.name);
                    let has = |kinds: &[CrateKind]| {
                        package.is_some_and(|package| package.crates.iter().any(|krate| kinds.contains(&krate.kind)))
                    };
                    (has(&[CrateKind::Lib, CrateKind::ProcMacro]), has(&[CrateKind::Bin]))
                })
                .collect();
            let archived = (&archives[..], asked, &binaries[..]);
            // The scratch root can make `target/` in the root, which is a write of the run.
            session.engine.wrote(&real.join("target"))?;
            let (built, toolchain) = verify(runtime, request, &real, archived, (&held, feed())).await?;
            (Some(built), Some(toolchain))
        }
        false => (None, None),
    };
    // The receipt and the file of each archive come last, and only after a verification that passed.
    let passed = verified
        .as_ref()
        .is_none_or(|built| built.outcome.is_ok() && built.report.failed.is_empty() && built.stale.is_none());
    if !wanted.list && passed {
        receipts(
            session,
            runtime,
            (root, &real),
            (&archives, toolchain),
            (&held, &shared),
        )
        .await?;
        for (archive, file) in &mut archives {
            let path = (real.join("target/package")).join(format!("{}-{}.crate", archive.name, archive.version));
            let key = (path.clone(), held.blob_path(&archive.blob));
            session.engine.get::<Packed>(runtime, &key).await?;
            *file = Some(path);
        }
    }
    let warnings = (archives.iter())
        .flat_map(|(archive, _)| view::cargo::untested(&view, &archive.name, &archive.registry))
        .collect();
    Ok(Packages {
        check,
        archives,
        asked,
        warnings,
        verified,
    })
}

/// Writes the receipt of each archive into the store, with the identity of the build
/// toolchain of the verification, or none when `--no-verify` skipped it. The operation `shared` flushes each receipt.
async fn receipts(
    session: &mut Session,
    runtime: &rt::Context,
    (root, real): (&Root, &Path),
    (archives, verified): (&[Archived], Option<B3>),
    (held, shared): (&Store, &Arc<Shared>),
) -> Result<(), Vec<Diagnostic>> {
    let facts = session.engine.get::<view::Facts>(runtime, root).await?;
    // The `view` record, the first line of the facts, holds the identity of the view.
    let view = view::read::places(facts.lines().next().unwrap_or_default()).and_then(|view| view.identity);
    let view = view.ok_or_else(view::read::unread)?;
    let receipts: Vec<((String, String), PackageReceipt)> = (archives.iter())
        .map(|(archive, _)| {
            let receipt = PackageReceipt {
                sha256: archive.sha256,
                blob: archive.blob,
                length: archive.length,
                format: crate::source::FORMAT,
                files: (archive.entries.iter())
                    .map(|entry| (entry.path.clone(), entry.source.clone(), entry.digest))
                    .collect(),
                root: real.display().to_string(),
                view,
                verified,
                publications: Vec::new(),
            };
            ((archive.name.clone(), archive.version.clone()), receipt)
        })
        .collect();
    let store = held.clone();
    let written = runtime
        .blocking(0, move || -> std::io::Result<Vec<PathBuf>> {
            (receipts.into_iter())
                .filter_map(|((name, version), mut receipt)| {
                    // A receipt that the store holds keeps the publish of the same bytes to each registry.
                    let held = store.read_package_receipt((&name, &version), &receipt.sha256);
                    if let Some(held) = &held {
                        receipt.publications.clone_from(&held.publications);
                    }
                    (held.as_ref() != Some(&receipt)).then(|| store.package_receipt((&name, &version), &receipt))
                })
                .collect()
        })
        .await;
    shared.keep(written.map_err(|error| vec![crate::exec::store_error(&error)])?);
    Ok(())
}

/// The verification build: the archives of the command as a registry gives them to a consumer. A
/// scratch root in `target/package/`, a workspace of its own, depends on each package of the request at its version.
/// Its session in this command lends each archive as a staged version, and builds the packages as dependency units,
/// with the events of the build in `feed`. Gives the build and the identity of its toolchain.
async fn verify(
    runtime: &rt::Context,
    request: &Request<'_>,
    real: &Path,
    (archives, asked, binaries): (&[Archived], usize, &[(bool, bool)]),
    (held, feed): (&Store, Option<Arc<Feed>>),
) -> Result<(Build, B3), Vec<Diagnostic>> {
    let staged: Vec<Staged> = (archives.iter())
        .map(|(archive, _)| Staged {
            registry: archive.registry.clone(),
            name: archive.name.clone(),
            version: Version::parse(&archive.version).unwrap_or(Version::new(0, 0, 0)),
            line: archive.line.clone(),
            checksum: archive.sha256,
            archive: held.blob_path(&archive.blob),
        })
        .collect();
    // The name of the scratch root: the BLAKE3 of the name, the version, and the checksum of each staged version.
    let named: String = (staged.iter())
        .map(|staged| format!("{} {} {}\n", staged.name, staged.version, staged.checksum))
        .collect();
    let scratch = real
        .join("target/package")
        .join(format!("verify-{}", B3::of(named.as_bytes()).hex().digits(32)));
    let manifest = scratch_manifest(real, &archives[..asked], binaries, runtime).await?;
    let domain_lock = real.join(crate::LOCK);
    let (dir, prune) = (scratch.clone(), real.join("target/package"));
    let written = runtime
        .blocking(0, move || -> std::io::Result<()> {
            std::fs::create_dir_all(dir.join("src"))?;
            write_new(&dir.join(crate::MANIFEST), manifest.as_bytes())?;
            write_new(&dir.join("src/lib.rs"), b"")?;
            // The resolve of a new scratch root prefers the versions of the lock of the domain of the first package.
            if !dir.join(crate::LOCK).exists() && domain_lock.is_file() {
                std::fs::copy(&domain_lock, dir.join(crate::LOCK))?;
            }
            std::fs::write(dir.join(".used"), b"")?;
            pruned(&prune, &dir);
            Ok(())
        })
        .await;
    written.map_err(|error| {
        let message = format!("cannot write the scratch root `{}`: {error}", scratch.display());
        vec![Diagnostic::error("SR5013", message)]
    })?;
    let inner = Request {
        start: &scratch,
        env: request.env,
        set: request.set,
        explain: false,
        counts: request.counts,
        locked: false,
        held: None,
        worker: Worker::Never,
        verify_reuse: false,
    };
    let (mut session, start) = Session::start(runtime, &inner).await?;
    let store = session.store("verify")?;
    if let Some(mut origins) = session.engine.reclaim::<Origins>() {
        origins.staged = staged;
        session.engine.lend(origins);
    }
    let found = project::find(runtime, &mut session.engine, &start).await;
    let result = match &found {
        Ok(scratch_root) => {
            session.lend_resolves(false);
            let plan = crate::plan::Request {
                packages: vec![verify_name(&archives[..asked]).to_owned()],
                ..crate::plan::Request::default()
            };
            let built = (session.build(
                runtime,
                &inner,
                scratch_root,
                (&plan, Mode::Build, store),
                (false, feed, None),
            ))
            .await;
            let toolchain = match session.engine.get::<project::Selected>(runtime, scratch_root).await {
                Ok(selection) => {
                    (session.engine.get::<Find>(runtime, &selection).await).map(|toolchain| toolchain.identity.digest())
                }
                Err(errors) => Err(errors),
            };
            let built = built.and_then(|built| toolchain.map(|toolchain| (built, toolchain)));
            (built, session.resolved().resolved)
        }
        Err(errors) => (Err(errors.clone()), Vec::new()),
    };
    let answer = session.answer(runtime, found.ok().as_deref(), false, result).await;
    // The command gives the warnings of the close of the verification build, such as SR5049.
    let warnings = answer.warnings;
    match answer.result {
        Ok((mut built, toolchain)) => {
            built.warnings.extend(warnings);
            Ok((built, toolchain))
        }
        Err(mut errors) => {
            errors.extend(warnings);
            Err(errors)
        }
    }
}

/// The name of the package of the scratch root: `verify`, or `verify-1` when a package of the request has that name.
fn verify_name(asked: &[Archived]) -> &'static str {
    match asked.iter().any(|(archive, _)| archive.name == "verify") {
        true => "verify-1",
        false => "verify",
    }
}

/// The `subrosa.toml` of the scratch root: an empty `[workspace]`, and the package
/// `verify` with one edge for each package of the request, `asked`, at its exact version, in its registry. Its crate is
/// empty and takes the first edition, which each toolchain of a project knows. A package
/// with binaries is an artifact need, with its library when it has one, as `binaries` says. It copies the `[toolchain]
/// channel`, the `[registries]`, and the `[policy]` of the root at `real`.
async fn scratch_manifest(
    real: &Path,
    asked: &[Archived],
    binaries: &[(bool, bool)],
    runtime: &rt::Context,
) -> Result<String, Vec<Diagnostic>> {
    let path = real.join(crate::MANIFEST);
    let root = runtime
        .blocking(0, move || std::fs::read_to_string(path))
        .await
        .unwrap_or_default();
    let mut text = format!(
        "[workspace]\n\n[package]\nname = \"{}\"\nversion = \"0.0.0\"\nedition = \"2015\"\n\n[deps]\n",
        verify_name(asked)
    );
    for ((archive, _), &(library, binary)) in asked.iter().zip(binaries) {
        let mut parts = vec![format!("version = \"={}\"", archive.version)];
        if archive.registry != crate::source::CRATES_IO {
            parts.push(format!("registry = {}", toml::quote(&archive.registry)));
        }
        if binary {
            parts.push("artifact = [\"bin\"]".to_owned());
            if library {
                parts.push("lib = true".to_owned());
            }
        }
        writeln!(text, "{} = {{ {} }}", toml::key(&archive.name), parts.join(", ")).unwrap_or_default();
    }
    text.push_str(&copied(&root));
    Ok(text)
}

/// The tables of the root manifest `text` that a scratch root takes: `channel` of `[toolchain]`, and `[registries]`
/// and `[policy]` whole. Each value keeps its text, under the header of its table. A text that does not parse gives
/// none.
fn copied(text: &str) -> String {
    let mut out = String::new();
    let Ok(document) = toml::parse(text.as_bytes()) else {
        return out;
    };
    let root = document.root();
    if let Ok(Some(toolchain)) = document.table(root, "toolchain")
        && let Some(channel) = document.get(toolchain, "channel")
    {
        writeln!(
            out,
            "\n[toolchain]\nchannel = {}",
            text.get(channel.span.range()).unwrap_or_default()
        )
        .unwrap_or_default();
    }
    for name in ["registries", "policy"] {
        if let Ok(Some(table)) = document.table(root, name) {
            writeln!(out, "\n[{name}]").unwrap_or_default();
            tables(&document, text, name, table, &mut out);
        }
    }
    out
}

/// Writes each value of `table`, at the key path `path` of `document`, with its text in `text`, into `out`. Then each
/// table below it, under its own header: `[[path.key]]` for each element of an array of tables.
fn tables(document: &toml::Document<'_>, text: &str, path: &str, table: &toml::Table<'_>, out: &mut String) {
    let mut below = Vec::new();
    for (key, node) in document.entries(table) {
        match &node.value {
            toml::Value::Table(inner) if inner.kind != toml::TableKind::Inline => below.push((key, node)),
            toml::Value::Array(array) if array.kind == toml::ArrayKind::OfTables => below.push((key, node)),
            _ => writeln!(
                out,
                "{} = {}",
                toml::key(&key.name),
                text.get(node.span.range()).unwrap_or_default()
            )
            .unwrap_or_default(),
        }
    }
    for (key, node) in below {
        let path = format!("{path}.{}", toml::key(&key.name));
        match &node.value {
            toml::Value::Table(inner) => {
                writeln!(out, "\n[{path}]").unwrap_or_default();
                tables(document, text, &path, inner, out);
            }
            toml::Value::Array(array) => {
                for element in document.items(array) {
                    if let toml::Value::Table(inner) = &element.value {
                        writeln!(out, "\n[[{path}]]").unwrap_or_default();
                        tables(document, text, &path, inner, out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Writes `bytes` at `path` unless the file holds them, so its stamp stays for the next run.
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match std::fs::read(path) {
        Ok(held) if held == bytes => Ok(()),
        _ => std::fs::write(path, bytes),
    }
}

/// Removes each scratch root of `dir` but the [`ROOTS`] newest, by the time of their last use, and `kept`.
fn pruned(dir: &Path, kept: &Path) {
    let mut roots: Vec<(std::time::SystemTime, PathBuf)> = (std::fs::read_dir(dir).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("verify-"))
        })
        .filter(|path| path != kept)
        .map(|path| {
            let used = std::fs::metadata(path.join(".used")).and_then(|metadata| metadata.modified());
            (used.unwrap_or(std::time::UNIX_EPOCH), path)
        })
        .collect();
    roots.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
    for (_, path) in roots.into_iter().skip(ROOTS - 1) {
        // An old verification root that stays costs space until the next prune.
        drop(std::fs::remove_dir_all(path));
    }
}

/// The packages of the request, then each publishable member that they depend on, to the closure,
/// and the count of the packages of the request. SR4010 for a package of the request with no registry.
/// SR1003 for each publication key of a package that its registry refuses ([`project::refused`]). SR4021 for each
/// package whose edition needs a newer rustc than its `rust-version` ([`crate::plan::unread_edition`]), and the errors
/// of [`selection`].
fn requested(
    members: &[Value<Package>],
    (names, view): (&Interner, &view::read::View),
    wanted: &Wanted,
    (root, start): (&Root, &std::path::Path),
) -> Result<(Vec<String>, usize), Vec<Diagnostic>> {
    let named = |package: &Package| names.text(package.name).to_owned();
    let find = |name: &str| members.iter().find(|package| named(package) == name);
    let mut all = selection(members, names, wanted, (root, start))?;
    let asked = all.len();
    let mut registries = Vec::with_capacity(all.len());
    for name in &all {
        let publish = find(name).and_then(|package| package.publish.as_deref());
        registries
            .push(crate::source::registry(name, publish, wanted.registry.as_deref()).map_err(|error| vec![error])?);
    }
    // Each member that the published form of a package names publishes with it, for the same registry.
    let mut at = 0;
    while at < all.len() {
        let registry = registries[at].clone();
        for member in view::cargo::needs(view, &all[at], &registry) {
            if !all.contains(&member) {
                all.push(member);
                registries.push(registry.clone());
            }
        }
        at += 1;
    }
    let refused: Vec<Diagnostic> = (all.iter())
        .filter_map(|name| Some((name, find(name)?)))
        .flat_map(|(name, package)| {
            (project::refused(name, package).into_iter()).chain(crate::plan::unread_edition(name, package))
        })
        .collect();
    if !refused.is_empty() {
        return Err(refused);
    }
    Ok((all, asked))
}

/// Each member of the published `Cargo.lock` of each package of `all` with a binary, with the registry of that package.
/// A package with no registry gives none: its archive is SR4010.
fn locked(
    members: &[Value<Package>],
    (names, view): (&Interner, &view::read::View),
    (all, wanted): (&[String], &Wanted),
) -> Vec<(String, String)> {
    let mut locked: Vec<(String, String)> = Vec::new();
    for package in members {
        let name = names.text(package.name);
        let binary = package.crates.iter().any(|krate| krate.kind == CrateKind::Bin);
        if !binary || !all.iter().any(|known| known == name) {
            continue;
        }
        let publish = package.publish.as_deref();
        let Ok(registry) = crate::source::registry(name, publish, wanted.registry.as_deref()) else {
            continue;
        };
        for member in view::cargo::lock_members(view, name, &registry) {
            let pair = (registry.clone(), member);
            if !locked.contains(&pair) {
                locked.push(pair);
            }
        }
    }
    locked
}

/// What the index of its registry lists now for each member of `locked`, read past each cache, with the
/// token `token` of `sr publish --token`. SR9001 when the session lends no origins.
async fn listings(
    session: &mut Session,
    runtime: &rt::Context,
    root: &Root,
    (locked, token): (&[(String, String)], Option<&str>),
) -> Result<Listings, Vec<Diagnostic>> {
    if locked.is_empty() {
        return Ok(Vec::new());
    }
    let outline = session.engine.get::<project::Load>(runtime, root).await?;
    let Some(origins) = session.engine.reclaim::<Origins>() else {
        return Err(vec![Diagnostic::error(
            "SR9001",
            "internal error: the command has no client of the network",
        )]);
    };
    let read = read(runtime, &origins, &outline.settings.registries, (locked, token)).await;
    session.engine.lend(origins);
    read
}

/// The listings of [`listings`], from the index that each registry serves itself, through `origins` and the root
/// `[registries]` of `registries`. Offline, it reads nothing, as the verification build reads no index: each record
/// keeps the checksum of the staged archive. So does each member of a registry whose index is a directory, which takes
/// no publish (SR7008).
async fn read(
    runtime: &rt::Context,
    origins: &Origins,
    registries: &[(String, String)],
    (locked, token): (&[(String, String)], Option<&str>),
) -> Result<Listings, Vec<Diagnostic>> {
    if origins.net.offline() {
        return Ok(Vec::new());
    }
    let mut homes: Vec<Home> = Vec::new();
    for (registry, _) in locked {
        if homes.iter().any(|home| home.registry == *registry) {
            continue;
        }
        if let Some(Location::Url(url)) = origins.home(registries, registry) {
            if let Some(token) = token {
                origins.credentials.give(registry, token.to_owned());
            }
            let (home, _) = Home::of(runtime, origins, (registry, url))
                .await
                .map_err(|error| vec![error])?;
            homes.push(home);
        }
    }
    let reads = (locked.iter()).filter_map(|(registry, name)| {
        let home = homes.iter().find(|home| home.registry == *registry)?;
        Some(async move { (registry.clone(), name.clone(), home.listed(&origins.net, name).await) })
    });
    let (mut listings, mut errors) = (Vec::with_capacity(locked.len()), Vec::new());
    for (registry, name, listed) in rt::all(reads.collect()).await {
        match listed {
            Ok(listed) => listings.push((registry, name, listed)),
            Err(error) => errors.push(error),
        }
    }
    match errors.is_empty() {
        true => Ok(listings),
        false => Err(errors),
    }
}

/// The packages of the request: each package that `wanted` names, else the member whose
/// directory holds `start`, else each member with `publish`. SR4003 for a name that no member has.
fn selection(
    members: &[Value<Package>],
    names: &Interner,
    wanted: &Wanted,
    (root, start): (&Root, &std::path::Path),
) -> Result<Vec<String>, Vec<Diagnostic>> {
    let named = |package: &Package| names.text(package.name).to_owned();
    if !wanted.packages.is_empty() {
        let unknown: Vec<Diagnostic> = (wanted.packages.iter())
            .filter(|name| !members.iter().any(|package| named(package) == **name))
            .map(|name| Diagnostic::error("SR4003", format!("no member is named `{name}`")))
            .collect();
        return match unknown.is_empty() {
            true => Ok(wanted.packages.clone()),
            false => Err(unknown),
        };
    }
    let holding = (members.iter())
        .filter(|package| start.starts_with(root.dir.join(&package.dir)))
        .max_by_key(|package| package.dir.components().count());
    if let Some(package) = holding {
        return Ok(vec![named(package)]);
    }
    Ok((members.iter())
        .filter(|package| package.publish.as_ref().is_none_or(|publish| !publish.is_empty()))
        .map(|package| named(package))
        .collect())
}

#[cfg(test)]
mod tests;
