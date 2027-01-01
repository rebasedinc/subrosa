//! Toolchain installation. Installs requested components from dist once per store. Creates sysroots for
//! component sets without rustup.
//!
//! ```text
//! toolchains-v1/
//!   manifests/<name>              each channel manifest that a lock pins, by its SHA-256
//!   files/<2 hex>/<62 hex>[-x]    each file once, by the BLAKE3 of its bytes; -x marks an executable
//!   components/<id>               the record of one component, and <id>.lock, its crash-released lock
//!   sysroots/<32 hex>/            a view: the sysroot of one set of components of one channel manifest
//!   borrowed/<32 hex>/            a view: a sysroot of rustup with the libraries that it lacks ([`Base`])
//!   rates/                        the notes of the rate of the link to each dist, and of the decode of xz
//! ```
//!
//! A component installs once. The lock holder downloads the archive and checks manifest SHA-256 as bytes arrive.
//! Decoding uses a CPU token, as compilation does. The writer of `source::archive` writes the files of the component
//! under its rules, and each file then goes to `files/` under its BLAKE3. An equal file there keeps its place. The
//! record of the component comes last, after the checksum holds, so a failed install leaves only files that their
//! names describe. A view links each file of the records of its set, in a directory that one rename publishes, and it
//! never changes. It also holds in `lib/rustlib` the files that rustup writes there (`rustup_files`).
//!
//! A custom toolchain is one component. The root manifest names its archive, which holds a whole sysroot at its top or
//! in one directory, and its view holds the files of that sysroot alone.

use std::{
    fs, io,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

use super::{
    Archive, Archives, Component, Origin, Selection,
    discover::{self, Located},
};
use crate::model::hash::FastSet;
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Sha256},
    engine::{
        Counts, Cx, Failure, Query,
        inputs::{PathKind, Written},
    },
    format::{
        lock,
        tar::{self, Event},
    },
    project::config::Machine,
    source::{
        Location, Origins,
        archive::{self, Body, Failed, Reading, Refused, Source},
    },
    store::{Node, Store},
    sys::{fs::At, net::client::Net, rt},
};

/// The dist that the channel manifests of the Rust project name in the URL of each archive. A dist at another URL or in
/// a directory is a mirror of it.
const RUST_DIST: &str = "https://static.rust-lang.org/dist";

/// The least download whose rate the store notes: the rate of a shorter transfer hides that of its link.
const NOTED: u64 = 8 << 20;

/// The rate at which a host with no note of its own decodes xz input, in bytes each second: an M1 Pro.
const DECODE: f64 = 29e6;

/// The bytes of the gzip archive of a component for each byte of its xz archive.
const RATIO: f64 = 1.6;

/// An archive with no directory of a component.
const NO_COMPONENT: Refused = Refused::Tar(tar::Error {
    rule: "the archive holds no component",
});

/// A path of the sysroot of a component, as its record holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    /// A file, by the BLAKE3 of its bytes, executable when the flag holds.
    File(bool, B3),
    /// A symbolic link to its target.
    Link(String),
}

/// The record of one component: each path of its sysroot with its item, sorted by path.
pub(crate) type Record = Vec<(String, Item)>;

/// A sysroot that rustup installed and that a view completes: its path, and a digest that changes with its compiler and
/// with its list of parts. The view links each entry of it and writes nothing there.
pub(crate) type Base = (PathBuf, B3);

/// An installed component set's sysroot, keyed by the base that it completes, by the SHA-256 of its channel manifest, and
/// by sorted component IDs. The store holds that manifest, because the set comes from it. A base that is no distribution
/// has none, and neither has a custom toolchain. The first requester creates its view. Missing components install
/// concurrently. The engine computes one query at a time, so each install uses an [`install`] job instead of a query. One
/// process makes each view, under its crash-released lock, and each other one waits for it. A new set makes a new view. A
/// warm run checks its recorded file stamps.
#[derive(Debug)]
pub(crate) struct Sysroot;

impl Query for Sysroot {
    const NAME: &'static str = "Sysroot";
    type Key = (Option<Base>, Option<Sha256>, Vec<Component>);
    type Value = PathBuf;

    async fn compute(cx: &mut Cx<'_>, (base, manifest, components): &Self::Key) -> Result<PathBuf, Failure> {
        let (store, place) = installer(cx).await?;
        let Some((net, dist)) = place else {
            // The check that made the view verified it.
            let view = held(&store, (base.as_ref(), *manifest, components));
            let found = cx.get::<PathKind>(&view).await?.is_some();
            return found.then_some(view).ok_or_else(|| vec![no_dist()]);
        };
        let (view, paths) = view(
            cx.runtime(),
            (&net, &store, &dist),
            (base.as_ref(), *manifest, components),
            cx.counts(),
        )
        .await?;
        for path in paths {
            cx.get::<Written>(&path).await?;
        }
        Ok(view)
    }
}

/// The view of `components`, sorted by ID, of the channel manifest whose SHA-256 is `manifest`, on `base`, in `store` (see
/// [`Sysroot`]). Each component that the store lacks installs at once from `dist`, and one process makes the view under
/// its crash-released lock.
///
/// # Errors
///
/// Each error of an install, and SR5002 for a store that fails or lacks the manifest.
pub(crate) async fn view(
    runtime: &rt::Context,
    (net, store, dist): (&Net, &Store, &Location),
    (base, manifest, components): (Option<&Base>, Option<Sha256>, &[Component]),
    counts: &Counts,
) -> Result<(PathBuf, Vec<PathBuf>), Failure> {
    let view = held(store, (base, manifest, components));
    let failed = |error: io::Error| vec![stored(&error)];
    let views = view.parent().unwrap_or(&view);
    fs::create_dir_all(views).at(views).map_err(failed)?;
    let lock = archive::exclusive(runtime, &view, |_| false)
        .await
        .at(&view)
        .map_err(failed)?;
    let missing = |manifest: Sha256| {
        failed(io::Error::new(
            io::ErrorKind::NotFound,
            format!("the channel manifest {manifest} is missing"),
        ))
    };
    let bytes = match (base, manifest) {
        (None, Some(manifest)) => Some(store.manifest(&manifest).ok_or_else(|| missing(manifest))?),
        _ => None,
    };
    let ids: Vec<_> = components.iter().map(Component::id).collect();
    if let Some(lock) = &lock {
        crate::store::name_components(lock, &ids).at(&view).map_err(failed)?;
    }
    // A missing clock or volume ID costs a digest check. On macOS, `place` makes a copy.
    let before = lock.as_ref().filter(|_| !cfg!(target_os = "macos")).and_then(|lock| {
        let start = crate::sys::fs::change_now(lock).ok()?;
        let volume = crate::sys::fs::Metadata::of_file(lock).ok()?.tuple.0;
        (volume != 0).then_some((volume, start))
    });
    let parent = store.toolchains("components");
    let downloads = ids.iter().filter(|id| !parent.join(id).is_file()).count();
    let installs = components
        .iter()
        .map(|component| install(runtime, (net, store, dist), (component, downloads), counts));
    let mut records = Vec::with_capacity(components.len());
    for (component, record) in components.iter().zip(rt::all(installs.collect()).await) {
        records.push((component.clone(), record.map_err(|error| vec![error])?));
    }
    let (store, dir, base) = (store.clone(), view.clone(), base.map(|(base, _)| base.clone()));
    let paths = runtime
        .blocking(0, move || {
            let mut paths: Vec<_> = ids.iter().map(|id| parent.join(id)).collect();
            let mut complete = dir.is_dir();
            for (_, record) in &records {
                paths.extend(blobs(&store, record).map(|(path, ..)| path));
            }
            placements(&records, |name, item| {
                let path = dir.join(name);
                if complete {
                    complete = match item {
                        Item::File(executable, digest) => matches_file(&store, &path, *executable, digest, before)?,
                        Item::Link(link) => fs::read_link(&path).is_ok_and(|target| target == Path::new(link)),
                    };
                }
                paths.push(path);
                Ok(())
            })?;
            match (&base, &bytes) {
                (None, None) => Ok(()),
                (None, Some(bytes)) => rustup_files(&dir.join("lib/rustlib"), (bytes, &records), |path, expected| {
                    if complete {
                        complete = match fs::File::open(path) {
                            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                            result => {
                                let file = result.at(path)?;
                                let mut bytes = Vec::with_capacity(expected.len());
                                file.take((expected.len() as u64).saturating_add(1))
                                    .read_to_end(&mut bytes)
                                    .at(path)?;
                                bytes == expected
                            }
                        };
                    }
                    paths.push(path.to_owned());
                    Ok(())
                }),
                (Some(base), _) => parts(base, |path, own| {
                    let (held, source) = (dir.join(path), base.join(path));
                    if !own {
                        complete = complete && fs::symlink_metadata(held).is_ok();
                        return Ok(());
                    }
                    let length = |path: &Path| fs::metadata(path).ok().map(|metadata| metadata.len());
                    complete = complete && length(&held) == length(&source);
                    paths.push(held);
                    Ok(())
                }),
            }?;
            if !complete {
                build(&store, &dir, (base.as_deref(), bytes.as_deref()), &records)?;
            }
            paths.sort_unstable();
            paths.dedup();
            Ok(paths)
        })
        .await
        .map_err(failed)?;
    Ok((view, paths))
}

/// The view directory for ID-sorted `components` of the channel manifest whose SHA-256 is `manifest`, on `base`, in
/// `store`, held against each sweep. Uses `sysroots/`, or `borrowed/` with a base, and the first 32 hex digits of the
/// BLAKE3 of the IDs, that SHA-256, and the base, one on each line. The SHA-256 of no bytes stands for no manifest.
pub(crate) fn held(
    store: &Store,
    (base, manifest, components): (Option<&Base>, Option<Sha256>, &[Component]),
) -> PathBuf {
    let manifest = manifest.unwrap_or_else(|| Sha256::of(b""));
    let ids: Vec<String> = (components.iter().map(Component::id))
        .chain([manifest.to_string()])
        .chain(
            base.into_iter()
                .flat_map(|(base, digest)| [base.display().to_string(), digest.to_string()]),
        )
        .collect();
    let views = store.toolchains(if base.is_some() { "borrowed" } else { "sysroots" });
    let view = views.join(B3::of(ids.join("\n").as_bytes()).hex().digits(32));
    store.hold(&view);
    view
}

/// Each item of `store` that the views `views` hold: each component that the lock of a view names,
/// or each component for a lock with no record, and each file of such a component. A component whose record does not
/// read holds nothing: its next install writes it again.
pub(crate) fn held_by(store: &Store, views: &[PathBuf]) -> Vec<PathBuf> {
    let components = store.toolchains("components");
    let mut ids = FastSet::default();
    for view in views {
        match crate::store::components_of(view) {
            Some(named) => ids.extend(named),
            None => ids.extend(
                (fs::read_dir(&components).into_iter().flatten().flatten())
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .filter(|name| !name.ends_with(".lock")),
            ),
        }
    }
    let (files, mut held) = (store.toolchains("files"), Vec::new());
    for id in ids {
        let Some(record) = store.component(&id).as_deref().and_then(read) else {
            continue;
        };
        held.push(components.join(&id));
        for (_, item) in record {
            if let Item::File(executable, digest) = item {
                held.push(files.join(file(&digest, executable)));
            }
        }
    }
    held
}

/// The components of an install, each for the host: `rustc`, `rust-std`, and then the tools that an install gives where
/// the channel manifest offers each.
pub(super) const COMPONENTS: [&str; 5] = ["rustc", "rust-std", "cargo", "rustfmt", "clippy"];

/// The distribution and the host components of a selection in ID order. A custom toolchain has one component.
/// Include declared tools in the first view. A second set of hard links would invalidate the first view's file stamps.
/// The plan selects additional target libraries. A local compiler or a missing pin needs no installation.
#[derive(Debug)]
pub(crate) struct Install;

impl Query for Install {
    const NAME: &'static str = "Install";
    type Key = Selection;
    type Value = Option<(Option<Location>, Vec<Component>)>;

    async fn compute(cx: &mut Cx<'_>, selection: &Selection) -> Result<Self::Value, Failure> {
        if selection.pin.is_none() && selection.custom.is_none() {
            return Ok(None);
        }
        if super::has_local(cx, selection).await? || discover::rustup(cx, selection).await?.is_some() {
            return Ok(None);
        }
        let set = match &selection.pin {
            Some(pin) => base(cx, pin, &selection.components).await?,
            None => vec![whole(selection)?],
        };
        let (_, place) = installer(cx).await?;
        Ok(Some((place.map(|(_, dist)| dist), set)))
    }
}

/// Include every available host tool in the initial view. Only the installed compiler can name its
/// actual host. The plan checks required tools against that host in [`super::declared`].
async fn base(cx: &mut Cx<'_>, pin: &lock::Toolchain, requested: &[String]) -> Result<Vec<Component>, Failure> {
    let name = discover::named(pin);
    let Some(host) = host() else {
        let message = format!("subrosa installs no toolchain on this host, and `subrosa.lock` records `{name}`");
        return Err(vec![Diagnostic::error("SR2001", message)]);
    };
    let mut wanted = Vec::with_capacity(COMPONENTS.len() + requested.len() * 2);
    wanted.extend(COMPONENTS.map(|component| (component, host.as_str())));
    for tool in requested {
        wanted.extend([(tool.as_str(), host.as_str()), (tool.as_str(), "*")]);
    }
    let mut parts = published(cx, pin, &wanted).await?.into_iter();
    let mut set = Vec::with_capacity(COMPONENTS.len() + requested.len());
    for component in COMPONENTS {
        if let Some(part) = parts.next().flatten() {
            set.push(part);
        } else if matches!(component, "rustc" | "rust-std") {
            return Err(vec![lacks(&name, component, &host)]);
        }
    }
    for _ in requested {
        set.extend(super::host_archive(&mut parts));
    }
    set.sort_by_cached_key(Component::id);
    set.dedup();
    Ok(set)
}

/// The custom toolchain of `selection` for this host, as one component.
///
/// # Errors
///
/// SR2001 for a host with no archive.
fn whole(selection: &Selection) -> Result<Component, Failure> {
    let name = selection.channel.as_deref().unwrap_or_default();
    let archives = selection.custom.as_ref().map_or(&[][..], |custom| &custom.archives);
    let host = host().unwrap_or_else(|| std::env::consts::OS.to_owned());
    if let Some((_, gzip)) = archives.iter().find(|(target, _)| *target == host) {
        return Ok(Component {
            name: name.to_owned(),
            target: host,
            archives: Archives {
                gzip: gzip.clone(),
                xz: None,
            },
            whole: true,
        });
    }
    let error = Diagnostic::error("SR2001", format!("the toolchain `{name}` has no archive for `{host}`"));
    let error = archives.iter().fold(error, |error, (host, _)| {
        error.note(format!("`subrosa.toml` names one for `{host}`"))
    });
    Err(vec![error.help(format!(
        "add `[toolchains.{name}.archives.{host}]`, or name its sysroot with the machine key `toolchains.{name}`"
    ))])
}

/// The toolchain that subrosa installs for `selection`: the view of the components of [`Install`], with those
/// components. `None` when subrosa installs none for it.
///
/// # Errors
///
/// SR2001 means a missing host, a missing archive, or a missing `rustc` in the channel manifest. SR2003 means missing
/// `rust-std`. Also returns manifest and install errors.
pub(super) async fn toolchain(
    cx: &mut Cx<'_>,
    selection: &Selection,
) -> Result<Option<(Located, Vec<Component>)>, Failure> {
    let Some((_, set)) = (*cx.get::<Install>(selection).await?).clone() else {
        return Ok(None);
    };
    let manifest = selection.pin.as_ref().map(|pin| pin.manifest);
    let view = (*cx.get::<Sysroot>(&(None, manifest, set.clone())).await?).clone();
    let name = match &selection.pin {
        Some(pin) => discover::named(pin),
        None => selection.channel.clone().unwrap_or_default(),
    };
    let located = Located {
        origin: Origin::Installed(name),
        rustc: view.join("bin").join(discover::RUSTC),
        sysroot: view,
        manifest: false,
        components: false,
    };
    Ok(Some((located, set)))
}

/// Whether the store lacks the toolchain that subrosa installs for `selection`, so its first reader waits for the install.
///
/// # Errors
///
/// Those of [`Install`].
pub(crate) async fn absent(cx: &mut Cx<'_>, selection: &Selection) -> Result<bool, Failure> {
    let install = cx.prepare::<Install>(selection).await?;
    let manifest = selection.pin.as_ref().map(|pin| pin.manifest);
    Ok(match (&*install, cx.store()) {
        (Some((Some(_), set)), Some(store)) => !held(&Store::new(store.to_path_buf()), (None, manifest, set)).is_dir(),
        _ => false,
    })
}

/// SR2001 for a component that the channel manifest of the toolchain `name` lacks for `target`, or SR2003 for a
/// standard library that it lacks.
pub(super) fn lacks(name: &str, component: &str, target: &str) -> Diagnostic {
    match component {
        "rust-std" => Diagnostic::error(
            "SR2003",
            format!("the toolchain `{name}` has no standard library for `{target}`"),
        )
        .note("its channel manifest holds no `rust-std` for the target"),
        _ => Diagnostic::error(
            "SR2001",
            format!("the toolchain `{name}` has no `{component}` for `{target}`"),
        )
        .note(format!("its channel manifest holds no `{component}` for the target")),
    }
}

/// Requested package-target pairs in `wanted` from the channel manifest pinned by lock record `pin`. Uses the store,
/// otherwise dist. Manifest bytes must match the record's SHA-256. `None` for each that it lacks.
///
/// # Errors
///
/// SR2004 for a manifest of other bytes, or one that does not read, and each error of the read of the dist.
pub(super) async fn published(
    cx: &mut Cx<'_>,
    pin: &lock::Toolchain,
    wanted: &[(&str, &str)],
) -> Result<Vec<Option<Component>>, Failure> {
    let digest = pin.manifest;
    let bytes = match super::channel::held(cx, digest).await {
        Some(bytes) => bytes,
        None => {
            let Some(dist) = crate::resolve::dist(cx).await? else {
                return Err(vec![no_dist()]);
            };
            // The dist keeps the manifest of each date, of each name of its channel.
            let path = super::manifest(&pin.channel).unwrap_or_default();
            let path = match path.contains('/') {
                true => path,
                false => format!("{}/{path}", pin.date),
            };
            super::channel::verified(cx, &dist, &path, (digest, "`subrosa.lock` records")).await?
        }
    };
    let unreadable = |why: String| {
        vec![Diagnostic::error(
            "SR2004",
            format!("the channel manifest {digest} does not read: {why}"),
        )]
    };
    let document = crate::format::toml::parse(&bytes).map_err(|error| unreadable(error.message()))?;
    (wanted.iter())
        .map(|&(name, target)| super::component(&document, name, target).map_err(unreadable))
        .collect()
}

/// Each target of the key with no standard library in the channel manifest of its lock record.
#[derive(Debug)]
pub(crate) struct Unpublished;

impl Query for Unpublished {
    const NAME: &'static str = "Unpublished";
    type Key = (lock::Toolchain, Vec<String>);
    type Value = Vec<String>;

    async fn compute(cx: &mut Cx<'_>, (pin, targets): &Self::Key) -> Result<Vec<String>, Failure> {
        let wanted: Vec<_> = targets.iter().map(|target| ("rust-std", target.as_str())).collect();
        let found = published(cx, pin, &wanted).await?;
        let lacking = targets.iter().zip(found).filter(|(_, found)| found.is_none());
        Ok(lacking.map(|(target, _)| target.clone()).collect())
    }
}

/// The host triple of each toolchain that subrosa installs: the triple that this subrosa runs
/// on, as rustup detects it. `None` on a host of no dist. A host that runs a bundle names itself so too.
pub(crate) fn host() -> Option<String> {
    // The triple names the base of the instruction set of the architecture of the host.
    let arch = match std::env::consts::ARCH {
        "riscv64" => "riscv64gc",
        "powerpc64" if cfg!(target_endian = "little") => "powerpc64le",
        arch => arch,
    };
    match std::env::consts::OS {
        "macos" => Some(format!("{arch}-apple-darwin")),
        "windows" => Some(format!("{arch}-pc-windows-msvc")),
        "linux" => {
            // A static release also runs on GNU systems. Only a machine with a musl loader can run a musl toolchain.
            #[cfg(target_env = "musl")]
            {
                static MUSL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                let musl = MUSL.get_or_init(|| {
                    let loader = format!("/lib/ld-musl-{arch}.so.1");
                    let gnu = match arch {
                        "x86_64" => "/lib64/ld-linux-x86-64.so.2",
                        "aarch64" => "/lib/ld-linux-aarch64.so.1",
                        _ => return true,
                    };
                    Path::new(&loader).is_file()
                        && (Path::new("/etc/alpine-release").is_file() || !Path::new(gnu).is_file())
                });
                if *musl {
                    return Some(format!("{arch}-unknown-linux-musl"));
                }
            }
            Some(format!("{arch}-unknown-linux-gnu"))
        }
        _ => None,
    }
}

/// The store, with the client of the network and the dist that an install reads. An engine with no key `dist` installs
/// nothing, so it has neither, and only the views that a check made serve it.
///
/// # Errors
///
/// SR5001 with no store, and SR2001 with no client.
async fn installer(cx: &mut Cx<'_>) -> Result<(Store, Option<(Arc<Net>, Location)>), Failure> {
    let key = cx.get::<Machine>(&"dist".to_owned()).await?;
    let net = cx.lent::<Origins>().map(|origins| Arc::clone(&origins.net));
    let Some(store) = cx.store().map(|store| Store::new(store.to_path_buf())) else {
        let error = Diagnostic::error(
            "SR5001",
            "subrosa installs a toolchain into the store, and the key `store` names none",
        );
        return Err(vec![error]);
    };
    match (net, key.as_deref()) {
        (_, None) => Ok((store, None)),
        (Some(net), Some(dist)) => Ok((store, Some((net, Location::parse(dist))))),
        (None, _) => Err(vec![no_dist()]),
    }
}

/// SR2001 for a machine with no dist.
pub(crate) fn no_dist() -> Diagnostic {
    Diagnostic::error(
        "SR2001",
        "subrosa installs a toolchain from a dist, and the key `dist` names none",
    )
    .help("set the machine key `dist` to `https://static.rust-lang.org/dist`, or to a mirror of it")
}

/// SR5002: a file effect of the toolchains of the store failed.
pub(super) fn stored(error: &io::Error) -> Diagnostic {
    Diagnostic::error("SR5002", format!("the store failed: {error}"))
}

/// The stored `component` record, installed from `dist` if absent. A custom toolchain needs no dist. Installs once per
/// store, regardless of process count ([`archive::exclusive`]). `downloads` counts the installs at once, which share the
/// link. Each decode runs on a token of `runtime`.
///
/// # Errors
///
/// SR2001 with an empty `dist`, SR7001 to SR7004 for a failed request, SR2004 for an archive that does not verify or
/// unpack, and SR5002 for a store that fails.
pub(crate) async fn install(
    runtime: &rt::Context,
    (net, store, dist): (&Net, &Store, &Location),
    (component, downloads): (&Component, usize),
    counts: &Counts,
) -> Result<Record, Diagnostic> {
    let id = component.id();
    let parent = store.toolchains("components");
    let path = parent.join(&id);
    store.hold(&path);
    let verified = || {
        let (store, id) = (store.clone(), id.clone());
        runtime.blocking(0, move || verified_record(&store, &id))
    };
    if let Some(record) = verified().await.map_err(|error| stored(&error))? {
        return Ok(record);
    }
    fs::create_dir_all(&parent)
        .at(&parent)
        .map_err(|error| stored(&error))?;
    let lock = archive::exclusive(runtime, &path, |_| false)
        .await
        .at(&path)
        .map_err(|error| stored(&error))?;
    if let Some(record) = verified().await.map_err(|error| stored(&error))? {
        return Ok(record);
    }
    if !component.whole && matches!(dist, Location::Dir(dir) if dir.as_os_str().is_empty()) {
        return Err(no_dist());
    }
    let download = download(
        runtime,
        (net, store, dist),
        (component, downloads),
        counts,
        Extract::finish,
    );
    let record = download.await?;
    let owned = store.clone();
    let commit = runtime.blocking(0, move || commit(&owned, &id, &record).map(|_| record));
    let record = commit.await.map_err(|error| stored(&error))?;
    counts.installed.fetch_add(1, Ordering::Release);
    drop(lock);
    Ok(record)
}

/// Writes the record of the component `id`. Each path of the component in the store. No install waits for the disk: the
/// operation flushes these files behind the command, and after a crash a new boot reads each file again
/// ([`matches_file`]). Windows flushed each file of an archive before its publication ([`archive::Writer`]).
fn commit(store: &Store, id: &str, record: &Record) -> io::Result<Vec<PathBuf>> {
    let mut files: Vec<_> = blobs(store, record).map(|(path, ..)| path).collect();
    let path = store.toolchains("components").join(id);
    store.hold_each(files.iter().chain([&path]).map(PathBuf::as_path));
    store.write_component(id, |bytes| written(record, bytes)).at(&path)?;
    let flushed = files.iter().filter(|_| !cfg!(windows)).chain([&path]);
    store.published(flushed.cloned().collect());
    files.push(path);
    Ok(files)
}

/// The `rust-std` of `target` that a build made from source: `archives`, each by its name and its path. Its record
/// names it, so equal archives are one component. With it, each path of the component in the store.
///
/// # Errors
///
/// SR5002 for a store that fails.
pub(crate) async fn keep(
    runtime: &rt::Context,
    store: &Store,
    (target, archives): (&str, Vec<(String, PathBuf)>),
) -> Result<(Component, Vec<PathBuf>), Diagnostic> {
    let mut extract = Extract::new(runtime.buffers().clone(), store, ("library", false), None);
    let (store, target) = (store.clone(), target.to_owned());
    let kept = move || {
        const CHUNK: usize = 64 * 1024;
        let mut bytes = extract.budget.vec(CHUNK).map_err(Refused::Io)?;
        bytes.resize(CHUNK, 0);
        for (name, path) in archives {
            let mut file = fs::File::open(&path).at(&path).map_err(Refused::Io)?;
            let size = file.metadata().at(&path).map_err(Refused::Io)?.len();
            extract.write(Event::Entry(tar::Entry {
                path: format!("library/rust-std/lib/rustlib/{target}/lib/{name}").as_bytes(),
                kind: tar::Kind::File,
                mode: 0,
                size,
                target: &[],
            }))?;
            let mut remaining = size;
            while remaining != 0 {
                let count = usize::try_from(remaining).unwrap_or(usize::MAX).min(CHUNK);
                file.read_exact(&mut bytes[..count]).at(&path).map_err(Refused::Io)?;
                extract.write(Event::Data(&bytes[..count]))?;
                remaining -= count as u64;
            }
            if file.read(&mut bytes[..1]).at(&path).map_err(Refused::Io)? != 0 {
                return Err(Refused::Entry {
                    path: path.display().to_string(),
                    rule: "grew while the installer read it",
                });
            }
        }
        let record = extract.finish()?;
        let mut bytes = Vec::new();
        written(&record, &mut bytes);
        let gzip = Archive {
            url: String::new(),
            hash: Sha256::of(&bytes),
        };
        let component = Component {
            name: "rust-std".to_owned(),
            target,
            archives: Archives { gzip, xz: None },
            whole: false,
        };
        let paths = commit(&store, &component.id(), &record).map_err(Refused::Io)?;
        Ok((component, paths))
    };
    runtime
        .blocking(0, kept)
        .await
        .map_err(|refused: Refused| Diagnostic::error("SR5002", format!("the store failed: {refused}")))
}

/// The files of `component` in a private directory of `store`, which goes when the writer drops. No record names them, so
/// no toolchain has them.
///
/// # Errors
///
/// Those of [`download`].
#[cfg(feature = "editor")]
pub(super) async fn unpacked(
    runtime: &rt::Context,
    place: (&Net, &Store, &Location),
    component: &Component,
) -> Result<(archive::Writer, PathBuf), Diagnostic> {
    let end = |extract: Extract| {
        let mut writer = extract.writer.ok_or(NO_COMPONENT)?;
        let root = writer.end()?.to_owned();
        Ok((writer, root))
    };
    download(runtime, place, (component, 1), &Counts::default(), end).await
}

/// What `end` makes of the files of `component`, which come from its archive in `dist`. `downloads` counts the downloads
/// at once, which share the link. Notes the rates of the link to the dist and of the decode.
///
/// # Errors
///
/// SR7001 to SR7004 for a failed request, and SR2004 for an archive that does not verify or unpack.
async fn download<T: Send + 'static>(
    runtime: &rt::Context,
    (net, store, dist): (&Net, &Store, &Location),
    (component, downloads): (&Component, usize),
    counts: &Counts,
    end: fn(Extract) -> Result<T, Refused>,
) -> Result<T, Diagnostic> {
    let (rates, origin) = (store.toolchains("rates"), origin(dist));
    let xz = (component.archives.xz.as_ref()).filter(|_| prefers_xz(&rates, &origin, downloads));
    let archive = xz.unwrap_or(&component.archives.gzip);
    let (source, shown) = located(dist, &archive.url);
    let unpacked = unpack(
        runtime,
        (net, store),
        (&source, archive, xz.is_some()),
        (component, counts),
        end,
    )
    .await;
    let (name, target) = (&component.name, &component.target);
    let (files, flow) = unpacked.map_err(|failed| {
        let mut refusal = false;
        let error = failed.diagnostic(&shown, |refused| {
            refusal = true;
            Diagnostic::error(
                "SR2004",
                format!("the archive of `{name}` for `{target}` is refused: {refused}"),
            )
            .note(format!(
                "subrosa downloaded it from `{shown}`, and wrote no record of it"
            ))
        });
        let kind = if component.whole { "toolchain" } else { "component" };
        match refusal {
            true => error,
            false => error.note(format!("subrosa installs the {kind} `{name}` for `{target}` from it")),
        }
    })?;
    let archive::Flow {
        received,
        waited,
        decoding,
    } = flow;
    // The archive of a custom toolchain comes over another link than the dist.
    if received >= NOTED && !component.whole {
        // The waits for bytes give the rate of the link. xz decoding can be slower than the network, leaving arriving
        // bytes in client buffers. Whole-install timing then measures decoding throughput, which would select xz for
        // every link.
        let link = received as f64 * downloads as f64 / waited.as_secs_f64();
        note(&rates, &format!("link {origin}"), link);
        if xz.is_some() {
            note(&rates, "xz", received as f64 / decoding.as_secs_f64());
        }
    }
    Ok(files)
}

/// Checks a local backend against the file digest from its verified distribution archive.
pub(super) async fn matches_component(
    cx: &mut Cx<'_>,
    component: &Component,
    path: &str,
    file: B3,
) -> Result<bool, Failure> {
    let Some(store) = cx.store().map(|root| Store::new(root.to_owned())) else {
        return Ok(false);
    };
    let id = component.id();
    let owned = store.clone();
    let cached = cx
        .runtime()
        .blocking(0, move || verified_record(&owned, &id))
        .await
        .map_err(|error| vec![stored(&error)])?;
    let record = if let Some(record) = cached {
        record
    } else {
        let Some(dist) = crate::resolve::dist(cx).await? else {
            return Ok(false);
        };
        let Some(net) = cx.lent::<Origins>().map(|origins| Arc::clone(&origins.net)) else {
            return Ok(false);
        };
        // An unavailable distribution keeps full native metadata observations for the installed backend.
        let Ok(record) = install(cx.runtime(), (&net, &store, &dist), (component, 1), cx.counts()).await else {
            return Ok(false);
        };
        record
    };
    Ok(record
        .binary_search_by(|(name, _)| name.as_str().cmp(path))
        .is_ok_and(|at| matches!(record[at].1, Item::File(_, digest) if digest == file)))
}

/// Where the archive at `url` of a channel manifest is in the dist `dist`, and how a diagnostic names it. The URL of the
/// Rust dist names the path of the archive in each mirror, as rustup reads a mirror.
fn located(dist: &Location, url: &str) -> (Source, String) {
    match (dist, url.strip_prefix(RUST_DIST)) {
        (Location::Url(base), Some(rest)) => (Source::Url(format!("{base}{rest}")), format!("{base}{rest}")),
        (Location::Dir(dir), Some(rest)) => {
            let path = dir.join(rest.trim_start_matches('/'));
            let shown = path.display().to_string();
            (Source::File(path), shown)
        }
        (_, None) => (Source::Url(url.to_owned()), url.to_owned()),
    }
}

/// Streams the archive at `source` through its readers and the writer of its component into `files/` of `store`, each
/// decode on a token of `runtime`. What `end` makes of the files, and the flow of the bytes after the head of the
/// response.
async fn unpack<T: Send + 'static>(
    runtime: &rt::Context,
    (net, store): (&Net, &Store),
    (source, archive, xz): (&Source, &Archive, bool),
    (component, counts): (&Component, &Counts),
    end: fn(Extract) -> Result<T, Refused>,
) -> Result<(T, archive::Flow), Failed> {
    let mut body = Body::open(net, source, None).await?;
    counts.installing.fetch_add(1, Ordering::Relaxed);
    type State<T> = (Sha256, Reading, Extract, fn(Extract) -> Result<T, Refused>);
    let named = (component.id(), component.whole);
    let extract = Extract::new(runtime.buffers().clone(), store, (&named.0, named.1), body.length());
    let reading = if component.whole {
        Reading::custom()
    } else {
        Reading::new(xz)
    };
    let state: State<T> = (archive.hash, reading, extract, end);
    let feed = |(_, reading, extract, _): &mut State<T>, batch: archive::Batch| {
        batch.consume(|bytes| reading.feed(bytes, &mut |event| extract.write(event)))
    };
    let finish = |(hash, reading, extract, end): State<T>| reading.finish(hash).and_then(|()| end(extract));
    archive::stream(runtime, &mut body, state, (feed, finish), archive::Bound::Cpu).await
}

/// The writer of one archive of a component. An entry `<archive>/<component>/<path>` goes to the writer
/// of `source::archive` as `<path>` of the sysroot, under the rules of a contained path. Each other entry is skipped:
/// the files at the top of the archive, such as `install.sh` and the licenses, and the `manifest.in` of the component.
/// Each entry of a `whole` sysroot goes to that writer, as `<path>` or as `./<path>`.
#[derive(Debug)]
struct Extract {
    budget: rt::Budget,
    /// The store, which holds each file of the component once.
    store: Store,
    /// `files/` of the store, which holds the temporary directory of the writer.
    files: PathBuf,
    id: String,
    whole: bool,
    /// The length of the archive, which bounds its entries.
    length: Option<u64>,
    /// The top directory of the archive, as its first entry names it.
    top: Option<String>,
    /// The writer, once an entry gives the prefix of each path of the sysroot.
    writer: Option<archive::Writer>,
    /// Whether the entry in progress is skipped, so its bytes go nowhere.
    skipped: bool,
}

impl Extract {
    fn new(budget: rt::Budget, store: &Store, (id, whole): (&str, bool), length: Option<u64>) -> Self {
        Self {
            budget,
            store: store.clone(),
            files: store.toolchains("files"),
            id: id.to_owned(),
            whole,
            length,
            top: None,
            writer: None,
            skipped: false,
        }
    }

    fn write(&mut self, event: Event<'_>) -> Result<(), Refused> {
        if let Event::Entry(entry) = &event {
            let refuse = |rule| Refused::Entry {
                path: String::from_utf8_lossy(entry.path).into_owned(),
                rule,
            };
            let path = std::str::from_utf8(entry.path).map_err(|_| refuse("has a name that is not UTF-8"))?;
            let prefix = if self.whole {
                // `tar -C <sysroot> .` writes each path below `./`.
                let dotted = path == "." || path.starts_with("./");
                Some(if dotted { "./".to_owned() } else { String::new() })
            } else {
                let (top, rest) = path.split_once('/').unwrap_or((path, ""));
                if *self.top.get_or_insert_with(|| top.to_owned()) != top {
                    return Err(refuse("is outside the directory of its archive"));
                }
                let component = rest.split_once('/').filter(|&(_, inner)| inner != "manifest.in");
                component.map(|(component, _)| format!("{top}/{component}/"))
            };
            self.skipped = prefix.is_none();
            if let (None, Some(prefix)) = (&self.writer, prefix) {
                let writer = archive::Writer::new(
                    self.budget.clone(),
                    &self.files,
                    &self.id,
                    prefix,
                    archive::bound(self.length),
                );
                self.writer = Some(writer.map_err(Refused::Io)?);
            }
        }
        // The bytes of a skipped entry go nowhere, and the next entry that the writer takes ends its file in progress.
        match (&mut self.writer, self.skipped) {
            (Some(writer), false) => writer.write(event),
            _ => Ok(()),
        }
    }

    /// Ends the writer, and moves each file of the component to `files/` under its digest, where no equal file is. The
    /// record of the component. A `whole` sysroot holds `rustc`. A vendor can put it beside other tools, as in `rust/`
    /// beside `llvm/`, and those go with the writer.
    fn finish(self) -> Result<Record, Refused> {
        let writer = self.writer.ok_or(NO_COMPONENT)?;
        let sysroot = match self.whole {
            true => {
                let rustc = format!("bin/{}", discover::RUSTC);
                writer.above(&rustc).ok_or(Refused::Entry {
                    path: rustc,
                    rule: "is missing",
                })?
            }
            false => String::new(),
        };
        let (mut made, mut record) = (FastSet::default(), Vec::new());
        writer.take(|path, node, at| {
            let Some(path) = path.strip_prefix(&sysroot) else {
                return Ok(());
            };
            let item = match *node {
                Node::File(executable, length, digest) => {
                    let name = file(&digest, executable);
                    let dir = name.split('/').next().unwrap_or_default();
                    if made.insert(dir.to_owned()) {
                        fs::create_dir_all(self.files.join(dir)).map_err(Refused::Io)?;
                    }
                    let target = self.files.join(&name);
                    self.store.hold(&target);
                    if !matches_file(&self.store, &target, executable, &digest, None).map_err(Refused::Io)? {
                        let missing = !target.try_exists().map_err(Refused::Io)?;
                        // Two components can publish the same file. Never move a shared name aside on Windows.
                        #[cfg(windows)]
                        let published = crate::sys::fs::replace_readonly(at, &target);
                        #[cfg(unix)]
                        let published = crate::sys::fs::rename_over(at, &target);
                        if let Err(error) = published
                            && !matches_file(&self.store, &target, executable, &digest, None).map_err(Refused::Io)?
                        {
                            return Err(Refused::Io(error));
                        }
                        if missing {
                            self.store.grew(crate::store::Class::Toolchains, length);
                        }
                    }
                    Item::File(executable, digest)
                }
                _ => Item::Link(fs::read_link(at).map_err(Refused::Io)?.display().to_string()),
            };
            record.push((path.to_owned(), item));
            Ok(())
        })?;
        record.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(record)
    }
}

/// Each distinct stored file in a component. The executable bit selects a separate file.
fn blobs<'a>(store: &Store, record: &'a Record) -> impl Iterator<Item = (PathBuf, bool, &'a B3)> {
    let files = store.toolchains("files");
    let mut seen = FastSet::default();
    record.iter().filter_map(move |(_, item)| {
        let Item::File(executable, digest) = item else {
            return None;
        };
        seen.insert((*executable, digest))
            .then(|| (files.join(file(digest, *executable)), *executable, digest))
    })
}

/// Checks a file against its recorded digest. In a view, `before` precedes verification of the stored files.
fn matches_file(
    store: &Store,
    path: &Path,
    executable: bool,
    digest: &B3,
    before: Option<(u64, i64)>,
) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result.at(path)?,
    };
    if !meta.is_file() || !meta.permissions().readonly() || cfg!(unix) && crate::store::executable(&meta) != executable
    {
        return Ok(false);
    }
    #[cfg(unix)]
    let meta = crate::sys::fs::Metadata::of(&meta);
    #[cfg(not(unix))]
    let meta = crate::sys::fs::metadata(path).at(path)?;
    // A hard link that predates the check still names the file that the component verified.
    // A write, rename or new link moves its change time. A copy needs its own check.
    if before.is_some_and(|(volume, start)| volume == meta.tuple.0 && meta.changed() > 0 && meta.changed() < start) {
        let source = store.toolchains("files").join(file(digest, executable));
        if fs::symlink_metadata(&source).is_ok_and(|entry| entry.is_file())
            && crate::sys::fs::same(path, &source)
            && crate::sys::fs::metadata(&source).is_ok_and(|current| current.tuple == meta.tuple)
        {
            return Ok(true);
        }
    }
    let notes = store.root().join(crate::sys::fs::DIGEST_NOTES).join("toolchain");
    Ok(crate::sys::fs::noted_this_boot(path, &notes, meta.tuple).at(path)? == *digest)
}

/// A component is ready only when the record reads and each file has its recorded digest.
fn verified_record(store: &Store, id: &str) -> io::Result<Option<Record>> {
    let Some(record) = store.component(id).as_deref().and_then(read) else {
        return Ok(None);
    };
    let files: Vec<_> = blobs(store, &record).collect();
    store.hold_each(files.iter().map(|(path, ..)| path.as_path()));
    for (path, executable, digest) in files {
        if !matches_file(store, &path, executable, digest, None)? {
            return Ok(None);
        }
    }
    Ok(Some(record))
}

/// The path of the file of `digest` in `files/`: `<2 hex>/<62 hex>`, with `-x` for an executable.
fn file(digest: &B3, executable: bool) -> String {
    let hex = digest.hex();
    let (dir, name) = hex.digits(64).split_at(2);
    format!("{dir}/{name}{}", if executable { "-x" } else { "" })
}

/// Appends the body of the record of `record` to `bytes`: a line `f <b3> <path>`, `x <b3> <path>`, or `l <target>
/// <path>` for each path.
fn written(record: &Record, bytes: &mut Vec<u8>) {
    for (path, item) in record {
        let hex;
        let (kind, field) = match item {
            Item::File(executable, digest) => {
                hex = digest.hex();
                (if *executable { "x" } else { "f" }, hex.digits(64))
            }
            Item::Link(target) => ("l", target.as_str()),
        };
        for part in [kind, " ", field, " ", path, "\n"] {
            bytes.extend_from_slice(part.as_bytes());
        }
    }
}

fn read(body: &[u8]) -> Option<Record> {
    let lines = std::str::from_utf8(body).ok()?.lines();
    (lines.map(|line| {
        let (kind, rest) = line.split_once(' ')?;
        let (field, path) = rest.split_once(' ')?;
        let digest = || format!("b3:{field}").parse().ok();
        let item = match kind {
            "f" => Item::File(false, digest()?),
            "x" => Item::File(true, digest()?),
            "l" => Item::Link(field.to_owned()),
            _ => return None,
        };
        Some((path.to_owned(), item))
    }))
    .collect()
}

/// Makes the view `view` of the components of `records`: each directory, and a link of each file, in a temporary
/// directory that one rename publishes. Without `llvm-tools`, also links rustc's `lib/libLLVM*` at
/// `lib/rustlib/<host>/lib`, matching llvm-tools bytes. `rust-objcopy` and macOS `rust-lld` search there. A path that
/// two components hold keeps the file of the first. Then the lists of rustup for the components of `manifest`, or each
/// entry of `base` that no component gave.
fn build(
    store: &Store,
    view: &Path,
    (base, manifest): (Option<&Path>, Option<&[u8]>),
    records: &[(Component, Record)],
) -> io::Result<()> {
    let name = view.file_name().unwrap_or_default().display();
    let staging = view.with_file_name(format!(".{name}.installing"));
    let files = store.toolchains("files");
    let mut made = FastSet::default();
    crate::sys::fs::publish_directory(view, &staging, |temporary| {
        fs::create_dir(temporary).at(temporary)?;
        placements(records, |path, item| {
            let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            if made.insert(parent.to_owned()) {
                let dir = temporary.join(parent);
                fs::create_dir_all(&dir).at(&dir)?;
            }
            let target = temporary.join(path);
            match item {
                Item::File(executable, digest) => {
                    let source = files.join(file(digest, *executable));
                    crate::sys::fs::place(&source, &target).at(&target)
                }
                Item::Link(link) => archive::symlink(link, &target).at(&target),
            }
        })?;
        let rustlib = temporary.join("lib/rustlib");
        fs::create_dir_all(&rustlib).at(&rustlib)?;
        match (base, manifest) {
            (None, None) => Ok(()),
            (None, Some(manifest)) => rustup_files(&rustlib, (manifest, records), |path, bytes| {
                fs::write(path, bytes).at(path)
            }),
            (Some(base), _) => {
                let bin = temporary.join("bin");
                fs::create_dir_all(&bin).at(&bin)?;
                let mut copies = Vec::new();
                parts(base, |path, own| {
                    let (source, target) = (base.join(path), temporary.join(path));
                    if fs::symlink_metadata(&target).is_ok() {
                        return Ok(());
                    }
                    if !own {
                        return crate::sys::fs::relink(&source, &target, true).at(&target);
                    }
                    crate::sys::fs::copy(&source, &target).at(&target)?;
                    copies.push(target);
                    Ok(())
                })?;
                copies.sort_unstable();
                // A later check compares only the length of a copy.
                crate::sys::fs::flush(store.root(), &copies)
            }
        }
    })
}

/// Visits each entry of the sysroot `base` in each directory that a view of it makes itself, and whether the view holds
/// its own file. rustc, rustdoc, and Clippy take the sysroot of the compiler library that they load, so a link to one of
/// them, or to that library, gives `base`. Windows has no link to a file for each user.
fn parts(base: &Path, mut visit: impl FnMut(&Path, bool) -> io::Result<()>) -> io::Result<()> {
    for dir in ["", "bin", "lib", "lib/rustlib"] {
        let listed = base.join(dir);
        for entry in fs::read_dir(&listed).at(&listed)? {
            let name = entry.at(&listed)?.file_name();
            let text = name.to_string_lossy();
            let program = text.strip_suffix(std::env::consts::EXE_SUFFIX).unwrap_or(&text);
            let own = ["rustc", "rustdoc", "clippy-driver"].contains(&program)
                || text.contains("rustc_driver")
                || cfg!(windows) && listed.join(&name).is_file();
            visit(&Path::new(dir).join(&name), own)?;
        }
    }
    Ok(())
}

/// Visits the first component that supplies each sysroot path, including the LLVM library beside the target tools.
fn placements(records: &[(Component, Record)], mut place: impl FnMut(&str, &Item) -> io::Result<()>) -> io::Result<()> {
    let llvm = records
        .iter()
        .any(|(component, _)| component.name.starts_with("llvm-tools"));
    let mut placed = FastSet::default();
    for (component, record) in records {
        let host = (!llvm && component.name == "rustc").then(|| format!("lib/rustlib/{}/lib/", component.target));
        for (path, item) in record {
            let alias = path
                .strip_prefix("lib/")
                .filter(|name| name.starts_with("libLLVM") && !name.contains('/'))
                .and_then(|name| Some(format!("{}{name}", host.as_ref()?)));
            for path in std::iter::once(path.as_str()).chain(alias.as_deref()) {
                if placed.insert(path.to_owned()) {
                    place(path, item)?;
                }
            }
        }
    }
    Ok(())
}

/// Visits each file that rustup writes into `rustlib` for the components of `records` from the channel manifest
/// `manifest`: `manifest-<component>` with a `file:` line for each path of the component, `components` with the name
/// of each component, `rust-installer-version`, and `multirust-channel-manifest.toml`. Oracle: the files that rustup
/// wrote for `nightly-2026-10-15`. The name of a component is `<name>-<target>`, or `<name>` with no target.
fn rustup_files(
    rustlib: &Path,
    (manifest, records): (&[u8], &[(Component, Record)]),
    mut visit: impl FnMut(&Path, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut names = String::new();
    for (component, record) in records {
        let name = match component.target.as_str() {
            "*" => component.name.clone(),
            target => format!("{}-{target}", component.name),
        };
        let files: String = (record.iter())
            .flat_map(|(path, _)| ["file:", path.as_str(), "\n"])
            .collect();
        let listed = rustlib.join(format!("manifest-{name}"));
        visit(&listed, files.as_bytes())?;
        names.push_str(&name);
        names.push('\n');
    }
    let written = [
        ("components", names.as_bytes()),
        ("rust-installer-version", b"3"),
        (super::MANIFEST, manifest),
    ];
    for (name, bytes) in written {
        let path = rustlib.join(name);
        visit(&path, bytes)?;
    }
    Ok(())
}

/// The dist origin used to key link-rate notes. Uses URL scheme and host, or a directory.
fn origin(dist: &Location) -> String {
    match dist {
        Location::Url(url) => {
            let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
            format!("{scheme}://{}", rest.split('/').next().unwrap_or(rest))
        }
        Location::Dir(dir) => dir.display().to_string(),
    }
}

/// Whether an install takes the xz archive of a component. With no note of
/// the rate of the link to the dist at `origin`, it does. Otherwise, does so while the rate shared by `downloads`
/// stays below 1.6 times host xz decoding throughput. Uses the throughput note, otherwise 29 MB/s.
fn prefers_xz(rates: &Path, origin: &str, downloads: usize) -> bool {
    let Some(link) = noted(rates, &format!("link {origin}")) else {
        return true;
    };
    link / (downloads.max(1) as f64) < RATIO * noted(rates, "xz").unwrap_or(DECODE)
}

/// The rate of the note `key` in `rates`, in bytes each second.
fn noted(rates: &Path, key: &str) -> Option<f64> {
    let bytes: [u8; 8] = crate::sys::fs::fetched(rates, key, usize::MAX)?.try_into().ok()?;
    Some(f64::from_le_bytes(bytes)).filter(|rate| rate.is_finite() && *rate > 0.0)
}

/// Notes the rate `rate`, in bytes each second, as the note `key` in `rates`. A note that cannot be written costs one
/// download in another format later.
fn note(rates: &Path, key: &str, rate: f64) {
    if rate.is_finite() && rate > 0.0 {
        crate::sys::fs::note_fetched(rates, key, &rate.to_le_bytes());
    }
}

/// Resolve the next compiler without touching the workspace lock. Only an explicit update requests this query.
pub(crate) struct Release;
impl Query for Release {
    const NAME: &'static str = "RustRelease";
    type Key = String;
    type Value = lock::Toolchain;

    async fn compute(cx: &mut Cx<'_>, channel: &String) -> Result<Self::Value, Failure> {
        let Some(dist) = crate::resolve::dist(cx).await? else {
            return Err(vec![Diagnostic::error("SR6006", "set `dist` to a Rust distribution")]);
        };
        let record = crate::resolve::published_toolchain(cx, channel, &dist).await?;
        let invalid = || {
            vec![Diagnostic::error(
                "SR2004",
                format!("the distribution does not supply `{channel}`"),
            )]
        };
        let pin = record.ok_or_else(invalid)?;
        let matches = match channel.as_str() {
            "stable" => pin.release.pre.is_empty(),
            "beta" | "nightly" => pin.release.pre.as_str().starts_with(channel.as_str()),
            _ if channel.starts_with("nightly-") => discover::named(&pin) == *channel,
            _ => {
                pin.release.pre.is_empty()
                    && (*channel == pin.release.to_string()
                        || *channel == format!("{}.{}", pin.release.major, pin.release.minor))
            }
        };
        if !matches {
            return Err(invalid());
        }
        Ok(pin)
    }
}

/// Preflight the entire component set before the installer publishes a view.
pub(crate) struct Requested;
impl Query for Requested {
    const NAME: &'static str = "RequestedRustComponents";
    type Key = Selection;
    type Value = Vec<Component>;

    async fn compute(cx: &mut Cx<'_>, selection: &Selection) -> Result<Self::Value, Failure> {
        let Some(pin) = &selection.pin else {
            return Err(vec![Diagnostic::error(
                "SR2001",
                "the project has no Rust distribution record",
            )]);
        };
        let mut set = base(cx, pin, &[]).await?;
        let host = host().ok_or_else(|| vec![Diagnostic::error("SR2001", "no distribution for this host")])?;
        set.extend(
            super::extras(
                cx,
                pin,
                &discover::named(pin),
                &host,
                selection.std.iter().map(String::as_str),
                &selection.components,
            )
            .await?,
        );
        set.sort_by_cached_key(Component::id);
        set.dedup();
        Ok(set)
    }
}

/// Read only the records named by a validated installation. A missing record cannot authorize deletion.
pub(super) fn files_of(store: &Store, ids: &[String]) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for id in ids {
        if id.is_empty() || id.contains(['/', '\\', ':']) || id.starts_with('.') || id.ends_with(".lock") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let record = store
            .component(id)
            .as_deref()
            .and_then(read)
            .ok_or(io::ErrorKind::InvalidData)?;
        files.push(store.toolchains("components").join(id));
        files.extend(blobs(store, &record).map(|(path, ..)| path));
    }
    files.sort_unstable();
    files.dedup();
    Ok(files)
}

#[cfg(test)]
mod tests;
