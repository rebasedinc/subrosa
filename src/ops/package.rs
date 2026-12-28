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
    engine::{Query, Value, inputs::RealPath},
    exec::{Feed, Packed, Report, Shared},
    format::{semver::Version, toml},
    model::{Interner, Names},
    plan::Context,
    project::{self, Crate, CrateKind, Entry, FeaturePolicy, Package, Root},
    source::{Archive, Files, Home, Listings, Location, Origins, Packaged, Staged, Unraised},
    store::{PackageReceipt, Store},
    sys::rt,
    toolchain::{Find, Mode},
    view::{self, cargo::Raised},
};

/// The most scratch roots of earlier commands that `target/package/` keeps.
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
    /// `--allow-dirty`: whether an archive can take a file that differs from the commit.
    pub dirty: bool,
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
    /// SR4035 for each archive that no commit holds, SR4036 for each one that raises a requirement of its manifest, and
    /// SR4014 for each test edge that the published form of an archive leaves out.
    pub warnings: Vec<Diagnostic>,
    /// The build of the archives as a consumer gets them, or `None` with `--no-verify` and `--list`.
    pub verified: Option<Build>,
}

/// `sr package`: the check of the packages of the request and of each publishable member that they depend
/// on, then the archive of each one, and its file in `target/package/`. SR5001 when no store is configured, SR4010 for a
/// named package with no registry, and SR4035 for a file that differs from the commit. The errors of the archives are
/// those of the query `Packaged`.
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
    let mut warnings = uncommitted(session, runtime, root, (&all, wanted, request.set)).await?;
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
    if !check.passed() {
        return Ok(Packages {
            check,
            archives: Vec::new(),
            asked: 0,
            warnings,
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
    let key = |name: &str, written: &Unraised| {
        let format = u32::from(crate::source::FORMAT);
        (
            root.clone(),
            (name.to_owned(), wanted.registry.clone(), listings.clone()),
            (plan.clone(), store.clone(), (!wanted.list, format, written.clone())),
        )
    };
    let mut archives = archived(session, runtime, all.iter().map(|name| key(name, &Vec::new()))).await?;
    let mut proofs: Vec<(String, Proof)> = Vec::new();
    let (mut verified, mut toolchain) = (None, None);
    if wanted.verify && !wanted.list {
        let packages: Vec<(&str, &Package)> = (all.iter())
            .filter_map(|name| {
                let names = project.names.read();
                let package = members.iter().find(|package| names.text(package.name) == name)?;
                Some((name.as_str(), &**package))
            })
            .collect();
        let mut roots = ROOTS + 1;
        // The scratch root can make `target/` in the root, which is a write of the run.
        session.engine.wrote(&real.join("target"))?;
        // Each archive with a raised requirement also has a form with the requirements of its manifest.
        let mut written: Unraised = (archives.iter())
            .filter(|(archive, _)| !archive.raised.is_empty())
            .map(|(archive, _)| {
                let packages = archive.raised.iter().map(|edge| edge.package.clone());
                (archive.name.clone(), packages.collect())
            })
            .collect();
        if !written.is_empty() {
            let forms = archived(session, runtime, all.iter().map(|name| key(name, &written))).await?;
            for (name, _) in &written {
                let of = |(archive, _): &&Archived| archive.name == *name;
                let raised = archives.iter().find(of).map_or(&[][..], |(archive, _)| &archive.raised);
                let lowest = (raised.iter().map(|edge| (edge.registry.clone(), edge.package.clone()))).collect();
                let asked: Vec<_> = packages.iter().filter(|(known, _)| known == name).copied().collect();
                // A consumer can take each feature, so a package that names no set proves all of them at once.
                let absent = FeaturePolicy::Mode("all");
                let mut sets = Vec::new();
                for (_, package) in &asked {
                    sets.extend(crate::plan::declared((package, &project.names.read()), &absent, &plan)?);
                }
                roots += sets.len();
                let scratch = Scratch {
                    archives: &forms,
                    names: &project.names,
                    asked,
                    lowest,
                };
                proofs.push((
                    name.clone(),
                    proof(runtime, request, &real, (&scratch, &sets), &held).await,
                ));
            }
            for ((_, packages), (_, proof)) in written.iter_mut().zip(&proofs) {
                packages.retain(|name| proof.as_ref().is_ok_and(|linked| linked.contains(name)));
            }
            archives = archived(session, runtime, all.iter().map(|name| key(name, &written))).await?;
        }
        let scratch = Scratch {
            archives: &archives,
            names: &project.names,
            asked: packages.into_iter().take(asked).collect(),
            lowest: Vec::new(),
        };
        let built = (scratch.built(runtime, request, &real, (&Context::default(), &held, feed()))).await?;
        (verified, toolchain) = (Some(built.build), Some(built.toolchain));
        let dir = real.join("target/package");
        runtime.blocking(0, move || pruned(&dir, roots)).await;
    }
    drop(session.engine.reclaim::<Report>());
    // The receipt and the file of each archive come last, and only after a verification that passed.
    if !wanted.list && verified.as_ref().is_none_or(Build::passed) {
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
    for (archive, _) in &archives {
        if !wanted.list && !archive.raised.is_empty() {
            let proof = proofs.iter().find(|(name, _)| *name == archive.name);
            warnings.push(bounds(archive, proof.map(|(_, proof)| proof)));
        }
        warnings.extend(view::cargo::untested(&view, &archive.name, &archive.registry));
    }
    Ok(Packages {
        check,
        archives,
        asked,
        warnings,
        verified,
    })
}

/// SR4035 for each package of `all` whose archive takes a file that differs from the commit, and for the keys of the root
/// manifest in `set`, the `--set` options: an error, or a warning with `--allow-dirty` and `--list`. One more warning names
/// each package whose archive no commit names.
async fn uncommitted(
    session: &mut Session,
    runtime: &rt::Context,
    root: &Root,
    (all, wanted, set): (&[String], &Wanted, &[(String, String)]),
) -> Result<Vec<Diagnostic>, Vec<Diagnostic>> {
    let permitted = wanted.dirty || wanted.list;
    let form = if permitted {
        Diagnostic::warning
    } else {
        Diagnostic::error
    };
    let (mut found, mut unnamed) = (Vec::new(), Vec::new());
    let set: Vec<String> = project::config::manifest_keys(set)
        .map(|key| format!("`--set {key}`"))
        .collect();
    if !set.is_empty() {
        let message = format!(
            "each archive takes {}, which no commit holds",
            crate::diagnostic::and(&set)
        );
        found.push(form("SR4035", message).help("write the key in the manifest, or permit it with `--allow-dirty`"));
    }
    for name in all {
        let selection = (session.engine)
            .get::<Files>(runtime, &(root.clone(), name.clone()))
            .await?;
        if selection.commit.is_none() {
            unnamed.push(format!("`{name}`"));
        }
        let files = &selection.uncommitted;
        if files.is_empty() {
            continue;
        }
        let count = match files.len() {
            1 => "a file that differs".to_owned(),
            count => format!("{count} files that differ"),
        };
        let mut diagnostic = form(
            "SR4035",
            format!("the archive of `{name}` takes {count} from the commit"),
        );
        for (path, ignored) in files {
            let ignored = if *ignored { ", which Git ignores" } else { "" };
            diagnostic = diagnostic.note(format!("`{path}`{ignored}"));
        }
        found.push(diagnostic.help("commit each file, or permit it with `--allow-dirty`"));
    }
    if !permitted && !found.is_empty() {
        return Err(found);
    }
    if !unnamed.is_empty() {
        let message = format!("no commit names the archive of {}", crate::diagnostic::and(&unnamed));
        found.push(
            Diagnostic::warning("SR4035", message)
                .note("no commit of a Git repository holds the package, so each file of its directory enters"),
        );
    }
    Ok(found)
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

/// The archive of each key of `keys`, with no file in `target/package/`.
async fn archived(
    session: &mut Session,
    runtime: &rt::Context,
    keys: impl Iterator<Item = <Packaged as Query>::Key>,
) -> Result<Vec<Archived>, Vec<Diagnostic>> {
    let mut archives = Vec::new();
    for key in keys {
        archives.push((session.engine.get::<Packaged>(runtime, &key).await?, None));
    }
    Ok(archives)
}

/// What the checks with the lowest versions gave: the packages that they link on this host, or the first set that fails
/// and its first error.
type Proof = Result<Vec<String>, (String, String)>;

/// The proof of the requirements that the manifest of the one package of `scratch` writes: a check of its archive in each
/// set of `sets`, where each package of `scratch.lowest` has the lowest version that the solution of the set permits.
async fn proof(
    runtime: &rt::Context,
    request: &Request<'_>,
    real: &Path,
    (scratch, sets): (&Scratch<'_>, &[Context]),
    held: &Store,
) -> Proof {
    let mut linked = Vec::new();
    for set in sets {
        match scratch.built(runtime, request, real, (set, held, None)).await {
            Ok(built) if built.build.passed() => linked.extend(built.linked),
            Ok(built) => return Err((set.name.clone(), first(&built.build))),
            Err(errors) => return Err((set.name.clone(), errors.first().map(said).unwrap_or_default())),
        }
    }
    Ok(linked)
}

/// `error` on one line.
fn said(error: &Diagnostic) -> String {
    format!("error[{}]: {}", error.code, error.message)
}

/// The first error of a build that failed.
fn first(built: &Build) -> String {
    let report = &built.report;
    if let Some(given) = report.rendered.iter().find(|given| given.reported.is_error()) {
        let code = (given.reported.code()).map_or_else(String::new, |code| format!("[{code}]"));
        let message = given.reported.message();
        let place =
            (given.reported.primary()).map_or_else(String::new, |span| format!(" ({}:{})", span.file, span.line));
        return format!("error{code}: {}{place}", message.lines().next().unwrap_or_default());
    }
    let coded = built.outcome.as_ref().err().and_then(|errors| errors.first());
    let coded = coded.or(built.stale.as_ref()).map(said);
    coded.or_else(|| report.unsaid.first().cloned()).unwrap_or_default()
}

/// SR4036 for `archive`, which raises requirements of its manifest to the versions that the lock tested: each one, and
/// why. `proof` is what the checks with the lowest versions gave, or `None` with `--no-verify`.
fn bounds(archive: &Archive, proof: Option<&Proof>) -> Diagnostic {
    let name = &archive.name;
    let mut raised = Vec::new();
    for Raised {
        package,
        written,
        tested,
        ..
    } in &archive.raised
    {
        let line = format!("`{package}`: `{written}` becomes `{tested}`, the version of the lock");
        // Several tables of a manifest can hold one requirement.
        if !raised.contains(&line) {
            raised.push(line);
        }
    }
    let count = match raised.len() {
        1 => "a requirement".to_owned(),
        count => format!("{count} requirements"),
    };
    let warning = Diagnostic::warning(
        "SR4036",
        format!("the archive of `{name}` raises {count} of its manifest"),
    );
    let warning = raised.into_iter().fold(warning, Diagnostic::note);
    let why = match proof {
        None => "`--no-verify` makes no check with a lower version".to_owned(),
        Some(Ok(_)) => format!("no check of `{name}` on this host links it, so none proves a lower version"),
        Some(Err((set, first))) => format!(
            "the check of `{name}` in the feature context `{set}` with the lowest permitted versions fails: {first}"
        ),
    };
    warning.note(why).help(
        "write the tested version in the manifest, or correct the package for the lower one. `[policy] features` names \
         the sets of features that the check takes",
    )
}

/// A scratch root in `target/package/`, a workspace of its own that depends on packages as a consumer does.
struct Scratch<'a> {
    /// The archive of each package of the command, which its session takes as a staged version.
    archives: &'a [Archived],
    /// The names of the packages.
    names: &'a Names,
    /// The packages that it depends on, each at the version of its archive.
    asked: Vec<(&'a str, &'a Package)>,
    /// The registry and the name of each package that takes its lowest permitted version, for a [`proof`]. Empty for the
    /// verification of the archives.
    lowest: Vec<(String, String)>,
}

/// What a [`Scratch`] built.
struct Verified {
    build: Build,
    /// The identity of its toolchain.
    toolchain: B3,
    /// The packages that the crates of its packages link.
    linked: Vec<String>,
}

impl Scratch<'_> {
    /// Builds the packages with the features of `set` as dependency units, or checks them for a [`proof`], with the events
    /// of the build in `feed`. Its resolve prefers the versions of the lock of the project.
    async fn built(
        &self,
        runtime: &rt::Context,
        request: &Request<'_>,
        real: &Path,
        (set, held, feed): (&Context, &Store, Option<Arc<Feed>>),
    ) -> Result<Verified, Vec<Diagnostic>> {
        let proves = !self.lowest.is_empty();
        let staged: Vec<Staged> = (self.archives.iter())
            .map(|(archive, _)| Staged {
                registry: archive.registry.clone(),
                name: archive.name.clone(),
                version: Version::parse(&archive.version).unwrap_or(Version::new(0, 0, 0)),
                line: archive.line.clone(),
                checksum: archive.sha256,
                archive: held.blob_path(&archive.blob),
            })
            .collect();
        let manifest = self.manifest(real, runtime, set).await?;
        // The name of the scratch root: the BLAKE3 of its manifest, and of the name, the version, and the checksum of
        // each staged version.
        let named: String = (staged.iter())
            .map(|staged| format!("{} {} {}\n", staged.name, staged.version, staged.checksum))
            .chain([manifest.clone()])
            .collect();
        let kind = if proves { "lowest" } else { "verify" };
        let name = format!("{kind}-{}", B3::of(named.as_bytes()).hex().digits(32));
        let scratch = real.join("target/package").join(name);
        let (dir, domain_lock) = (scratch.clone(), real.join(crate::LOCK));
        let written = runtime
            .blocking(0, move || -> std::io::Result<()> {
                std::fs::create_dir_all(dir.join("src"))?;
                write_new(&dir.join(crate::MANIFEST), manifest.as_bytes())?;
                write_new(&dir.join("src/lib.rs"), b"")?;
                // The resolve of a new scratch root prefers the versions of the lock of the domain of the first package.
                if !dir.join(crate::LOCK).exists() && domain_lock.is_file() {
                    std::fs::copy(&domain_lock, dir.join(crate::LOCK))?;
                }
                std::fs::write(dir.join(".used"), b"")
            })
            .await;
        written.map_err(|error| {
            let message = format!("cannot write the scratch root `{}`: {error}", scratch.display());
            vec![Diagnostic::error("SR5013", message)]
        })?;
        // A consumer builds with keys of its own.
        let set = project::config::machine_keys(request.set);
        let inner = Request {
            start: &scratch,
            env: request.env,
            set: &set,
            explain: false,
            counts: request.counts,
            locked: false,
            held: None,
            worker: Worker::Never,
            verify_reuse: false,
        };
        let (mut session, start) = Session::start(runtime, &inner).await?;
        session.judges = false;
        let store = session.store("verify")?;
        let consumer = self.consumer().to_owned();
        let asked: Vec<String> = self.asked.iter().map(|(name, _)| (*name).to_owned()).collect();
        if let Some(mut origins) = session.engine.reclaim::<Origins>() {
            (origins.staged, origins.lowest) = (staged, self.lowest.clone());
            session.engine.lend(origins);
        }
        let found = project::find(runtime, &mut session.engine, &start).await;
        let result = match &found {
            Ok(root) => {
                session.lend_resolves(false);
                let plan = crate::plan::Request {
                    packages: vec![consumer],
                    ..crate::plan::Request::default()
                };
                let mode = if proves { Mode::Check } else { Mode::Build };
                let run = async {
                    let options = (false, feed, None);
                    let build = (session.build(runtime, &inner, root, (&plan, mode, store), options)).await?;
                    let selection = session.engine.get::<project::Selected>(runtime, root).await?;
                    let toolchain = session.engine.get::<Find>(runtime, &selection).await?;
                    let linked = match build.passed() {
                        true => linked(&mut session, runtime, (root, &plan, mode), &asked).await?,
                        false => Vec::new(),
                    };
                    Ok(Verified {
                        build,
                        toolchain: toolchain.identity.digest(),
                        linked,
                    })
                };
                let built = run.await;
                (built, session.resolved().resolved)
            }
            Err(errors) => (Err(errors.clone()), Vec::new()),
        };
        let answer = session.answer(runtime, found.ok().as_deref(), false, result).await;
        // The command gives the warnings of the close of the build, such as SR5049.
        let warnings = answer.warnings;
        match answer.result {
            Ok(mut built) => {
                built.build.warnings.extend(warnings);
                Ok(built)
            }
            Err(mut errors) => {
                errors.extend(warnings);
                Err(errors)
            }
        }
    }

    /// The name of the package of the scratch root: `verify`, or `verify-1` when it depends on a package of that name.
    fn consumer(&self) -> &'static str {
        match self.asked.iter().any(|(name, _)| *name == "verify") {
            true => "verify-1",
            false => "verify",
        }
    }

    /// The `subrosa.toml` of the scratch root: an empty `[workspace]`, and its package with one edge for each package
    /// that it depends on, at its exact version, in its registry, with the features of `set`. Its crate is empty and takes
    /// the first edition, which each toolchain of a project knows. Each program that the features turn on is an artifact
    /// need, with the library of its package. The manifest copies the `[toolchain] channel`, the `[registries]`, and the
    /// `[policy]` of the root at `real`.
    async fn manifest(&self, real: &Path, runtime: &rt::Context, set: &Context) -> Result<String, Vec<Diagnostic>> {
        let path = real.join(crate::MANIFEST);
        let root = runtime
            .blocking(0, move || std::fs::read_to_string(path))
            .await
            .unwrap_or_default();
        let mut text = format!(
            "[workspace]\n\n[package]\nname = \"{}\"\nversion = \"0.0.0\"\nedition = \"2015\"\n\n[deps]\n",
            self.consumer()
        );
        let names = self.names.read();
        for &(name, package) in &self.asked {
            let Some((archive, _)) = self.archives.iter().find(|(archive, _)| archive.name == name) else {
                continue;
            };
            let mut parts = vec![format!("version = \"={}\"", archive.version)];
            if archive.registry != crate::source::CRATES_IO {
                parts.push(format!("registry = {}", toml::quote(&archive.registry)));
            }
            let every = package.features.iter().filter(|_| set.request.all_features);
            let every = every.map(|feature| names.text(feature.name));
            let features: Vec<&str> = every.chain(set.features().iter().map(String::as_str)).collect();
            if !features.is_empty() {
                parts.push(format!("features = {}", toml::string_array(features)));
            }
            if !set.request.default_features {
                parts.push("default-features = false".to_owned());
            }
            let library =
                (package.crates.iter()).any(|krate| matches!(krate.kind, CrateKind::Lib | CrateKind::ProcMacro));
            let enabled = crate::plan::enabled((package, &names), &set.request);
            let on = |krate: &Crate| {
                (krate.requires.iter().map(|&feature| names.text(feature))).all(|feature| {
                    let entry = feature.split_once('/').map(|(dep, name)| Entry::Weak(dep, name));
                    enabled.contains(&entry.unwrap_or(Entry::Feature(feature)))
                })
            };
            let mut programs: Vec<String> = (package.crates.iter())
                .filter(|krate| krate.kind == CrateKind::Bin && on(krate))
                .map(|krate| format!("bin:{}", names.text(krate.name)))
                .collect();
            // With no crate to build, each program is a need, and the error names the features that it requires.
            if programs.is_empty() && !library {
                programs.push("bin".to_owned());
            }
            if !programs.is_empty() {
                parts.push(format!("artifact = {}", toml::string_array(programs)));
                if library {
                    parts.push("lib = true".to_owned());
                }
            }
            writeln!(text, "{} = {{ {} }}", toml::key(name), parts.join(", ")).unwrap_or_default();
        }
        text.push_str(&copied(&root));
        Ok(text)
    }
}

/// The name of each package whose library or file a crate of a package of `packages` takes, in the plan of `request`.
async fn linked(
    session: &mut Session,
    runtime: &rt::Context,
    (root, request, mode): (&Root, &crate::plan::Request, Mode),
    packages: &[String],
) -> Result<Vec<String>, Vec<Diagnostic>> {
    let key = crate::plan::Plan::key(root, request, mode);
    let plan = session.engine.get::<crate::plan::Plan>(runtime, &key).await?;
    let names = session.engine.names().read();
    Ok((plan.units.iter())
        .filter(|unit| packages.iter().any(|name| name == names.text(unit.package)))
        .flat_map(|unit| &unit.inputs)
        .map(|input| names.text(plan.units[input.unit().index()].package).to_owned())
        .collect())
}

/// The tables of the root manifest `text` that a scratch root takes: `channel` of `[toolchain]`, `[registries]` whole,
/// and `[policy]` without the keys of a package, which name features that the scratch package lacks. Each value keeps
/// its text, under the header of its table. A text that does not parse gives none.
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
        if path == "policy" && project::PACKAGE_POLICY.contains(&&*key.name) {
            continue;
        }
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

/// Removes each scratch root of `dir` but the `kept` newest, by the time of their last use.
fn pruned(dir: &Path, kept: usize) {
    let mut roots: Vec<(std::time::SystemTime, PathBuf)> = (std::fs::read_dir(dir).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| {
            (path.file_name().map(|name| name.to_string_lossy()))
                .is_some_and(|name| name.starts_with("verify-") || name.starts_with("lowest-"))
        })
        .map(|path| {
            let used = std::fs::metadata(path.join(".used")).and_then(|metadata| metadata.modified());
            (used.unwrap_or(std::time::UNIX_EPOCH), path)
        })
        .collect();
    roots.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
    for (_, path) in roots.into_iter().skip(kept) {
        // An old scratch root that stays costs space until the next prune.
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
