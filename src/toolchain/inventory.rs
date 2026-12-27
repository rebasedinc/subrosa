//! Inspect existing installations without asking the installer for a missing component.

use std::{
    io,
    path::{Path, PathBuf},
};

use super::{MANIFEST, RUSTC, Selection, discover};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::{
        Cx, Engine, Failure, Query,
        inputs::{Home, Probe},
    },
    format::lock,
    project::config::Setting,
    store::Store,
    sys::rt,
};

/// The borrowed compiler a build would use. A missing one leaves the installation decision to the caller.
pub(crate) struct Borrowed;

impl Query for Borrowed {
    const NAME: &'static str = "Borrowed";
    type Key = Selection;
    type Value = Option<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, selection: &Selection) -> Result<Self::Value, Failure> {
        Ok(discover::local_or_rustup(cx, selection).await?.map(|tool| tool.sysroot))
    }
}

/// The sysroot of the compiler a build would use, when this host already holds it: the borrowed one, else the view of
/// the toolchain of the lock in the store. It installs nothing.
#[cfg(feature = "editor")]
pub(crate) struct Installed;

#[cfg(feature = "editor")]
impl Query for Installed {
    const NAME: &'static str = "InstalledSysroot";
    type Key = Selection;
    type Value = Option<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, selection: &Selection) -> Result<Self::Value, Failure> {
        let borrowed = cx.get::<Borrowed>(selection).await?;
        if borrowed.is_some() {
            return Ok((*borrowed).clone());
        }
        match super::install::toolchain(cx, selection).await {
            Err(errors) if errors == [super::no_dist()] => Ok(None),
            found => Ok(found?.map(|(located, _)| located.sysroot)),
        }
    }
}

/// The default directory contains one compiler record named by its managed view ID.
/// Reading the directory and the record invalidates a warm selection after a switch.
pub(crate) struct User;

impl Query for User {
    const NAME: &'static str = "UserRust";
    type Key = PathBuf;
    type Value = Option<lock::Toolchain>;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Self::Value, Failure> {
        // A filesystem without an exchange can stop between the two moves. Track both names until the next switch.
        let mut dir = dir.clone();
        let mut entries = cx.get::<crate::engine::inputs::DirEntries>(&dir).await?;
        if entries.is_none() {
            dir = dir.with_file_name("switch").join("previous");
            entries = cx.get::<crate::engine::inputs::DirEntries>(&dir).await?;
        }
        let Some(entries) = entries.as_ref() else {
            return Ok(None);
        };
        let mut entries = entries.into_iter();
        let invalid = || {
            vec![
                Diagnostic::error("SR2001", "invalid user compiler selection")
                    .help("inspect the user default in the toolchain store"),
            ]
        };
        let path = dir.join(entries.next().ok_or_else(invalid)?.name);
        if !view_name(&path) || entries.next().is_some() {
            return Err(invalid());
        }
        let bytes = cx.read(&path).await?.ok_or_else(invalid)?;
        let Ok(lock::Read::One(record)) = lock::read(&bytes) else {
            return Err(invalid());
        };
        record.build.map(|pin| Some(*pin)).ok_or_else(invalid)
    }
}

/// Publish a complete selection only after the corresponding view exists.
pub(crate) fn select(
    store: &Store,
    view: &Path,
    pin: &lock::Toolchain,
    old: Option<&lock::Toolchain>,
) -> io::Result<()> {
    let _guard = store.try_run_lock()?;
    let dir = store.toolchains("default");
    let id = view.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let encode = |pin: &lock::Toolchain| {
        lock::write(&lock::Lock {
            build: Some(Box::new(pin.clone())),
            ..lock::Lock::default()
        })
    };
    let bytes = encode(pin);
    if !matches!(lock::read(bytes.as_bytes()), Ok(lock::Read::One(lock)) if lock.build.as_deref() == Some(pin))
        || !view_name(view)
        || !view.is_dir()
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    crate::sys::fs::recover_directory(&dir, &store.toolchains("switch"))?;
    if let Some(old) = old {
        let mut entries = std::fs::read_dir(&dir)?;
        let path = entries.next().ok_or(io::ErrorKind::InvalidData)??.path();
        if entries.next().is_some() || !view_name(&path) || std::fs::read(path)? != encode(old).as_bytes() {
            return Err(io::Error::other("the user compiler changed during installation"));
        }
    } else if dir.try_exists()? {
        return Err(io::Error::other("another command set the user compiler"));
    }
    crate::sys::fs::publish_directory(&dir, &store.toolchains("switch"), |stage| {
        std::fs::create_dir(stage)?;
        std::fs::write(stage.join(id), bytes)
    })
}

/// One immutable component set or one external compiler directory.
#[derive(Debug)]
pub(crate) struct Installation {
    pub(crate) path: PathBuf,
    /// Whether subrosa installed it. Another one is borrowed.
    pub(crate) managed: bool,
    pub(crate) channel: String,
    pub(crate) release: String,
    pub(crate) host: String,
    pub(crate) components: Vec<String>,
    pub(crate) targets: Vec<String>,
    pub(crate) manifest: Option<Sha256>,
    pub(crate) workspaces: Vec<PathBuf>,
    pub(crate) last_use: Option<i64>,
    pub(crate) reclaimable: u64,
    pub(crate) selected: Option<String>,
    pub(crate) retained: bool,
}

/// Rustup installations and machine overrides may name the same directory.
pub(crate) async fn inventory(
    runtime: &rt::Context,
    engine: &mut Engine,
    settings: &[Setting],
    store: Option<&Store>,
) -> Result<Vec<Installation>, Failure> {
    let key = ("RUSTUP_HOME".to_owned(), ".rustup".to_owned());
    let home = engine.get::<Home>(runtime, &key).await?;
    let mut dirs = Vec::new();
    for (parent, managed) in [
        (store.map(|store| store.toolchains("sysroots")), true),
        (home.as_deref().map(|home| home.join("toolchains")), false),
    ] {
        let Some(dir) = parent else { continue };
        let entries = engine.get::<crate::engine::inputs::DirEntries>(runtime, &dir).await?;
        if let Some(entries) = entries.as_ref() {
            for entry in entries {
                let path = dir.join(entry.name);
                if !path.is_dir() || (managed && (!view_name(&path) || path.is_symlink())) {
                    continue;
                }
                dirs.push((path, managed, None));
            }
        }
    }
    for setting in settings {
        if let Some(name) = setting.key.strip_prefix("toolchains.")
            && !setting.value.is_empty()
        {
            dirs.push((PathBuf::from(&setting.value), false, Some(name.to_owned())));
        }
    }
    let mut found = Vec::new();
    let mut known = crate::model::hash::FastSet::default();
    for (path, managed, alias) in dirs {
        let compiler = path.join("bin").join(RUSTC);
        if !compiler.is_file() || !known.insert(crate::sys::fs::real(&path).unwrap_or_else(|_| path.clone())) {
            continue;
        }
        let rustlib = path.join("lib/rustlib");
        let names = engine.read(runtime, &rustlib.join("components")).await?;
        let names = names.as_deref().map_or(&[][..], |bytes| &bytes[..]);
        let listed = std::str::from_utf8(names).map_err(|error| {
            vec![Diagnostic::error(
                "SR2002",
                format!("cannot read components in `{}`: {error}", path.display()),
            )]
        })?;
        let custom = managed.then(|| custom(&path)).flatten();
        let (release, host, manifest, channel) = if managed && custom.is_none() {
            let invalid = || {
                vec![Diagnostic::error(
                    "SR2004",
                    format!("invalid toolchain metadata in `{}`", path.display()),
                )]
            };
            let bytes = engine
                .read(runtime, &rustlib.join(MANIFEST))
                .await?
                .ok_or_else(invalid)?;
            let (release, date, _) = super::published(&bytes).ok_or_else(invalid)?;
            let host = listed
                .lines()
                .find_map(|name| name.strip_prefix("rustc-"))
                .ok_or_else(invalid)?;
            let channel = match release.pre.as_str() {
                "" => "stable".to_owned(),
                pre if pre.starts_with("beta") => format!("beta-{date}"),
                _ => format!("nightly-{date}"),
            };
            (release.to_string(), host.to_owned(), Some(Sha256::of(&bytes)), channel)
        } else {
            let verbose = engine.get::<Probe>(runtime, &(compiler, vec!["-vV".into()])).await?;
            let field = |prefix| {
                verbose
                    .lines()
                    .find_map(|line| line.strip_prefix(prefix))
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        vec![Diagnostic::error(
                            "SR2002",
                            format!("incomplete compiler identity in `{}`", path.display()),
                        )]
                    })
            };
            let host = field("host: ")?;
            let name = custom.unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
            let channel = alias.unwrap_or_else(|| name.strip_suffix(&format!("-{host}")).unwrap_or(&name).to_owned());
            (field("release: ")?, host, None, channel)
        };
        let suffix = format!("-{host}");
        let mut targets = Vec::new();
        let mut components = Vec::new();
        for name in listed.lines() {
            if let Some(target) = name.strip_prefix("rust-std-") {
                targets.push(target.to_owned());
            } else {
                let name = name.strip_suffix(&suffix).unwrap_or(name);
                components.push(name.strip_suffix("-preview").unwrap_or(name).to_owned());
            }
        }
        if listed.is_empty() {
            for tool in ["rustc", "cargo", "rustfmt", "clippy-driver", "rust-analyzer", "rustdoc"] {
                if path
                    .join("bin")
                    .join(format!("{tool}{}", std::env::consts::EXE_SUFFIX))
                    .is_file()
                {
                    components.push(tool.to_owned());
                }
            }
            let entries = engine
                .get::<crate::engine::inputs::DirEntries>(runtime, &rustlib)
                .await?;
            if let Some(entries) = entries.as_ref() {
                for entry in entries {
                    if rustlib.join(entry.name).join("lib").is_dir() {
                        targets.push(entry.name.to_string_lossy().into_owned());
                    }
                }
            }
        }
        targets.sort_unstable();
        components.sort_unstable();
        found.push(Installation {
            retained: managed
                && store.is_some_and(|store| {
                    store
                        .toolchains("retained")
                        .join(path.file_name().unwrap_or_default())
                        .is_dir()
                }),
            path,
            managed,
            channel,
            release,
            host,
            components,
            targets,
            manifest,
            workspaces: Vec::new(),
            last_use: None,
            reclaimable: 0,
            selected: None,
        });
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// `<name>-<host>` of the custom toolchain whose view is `view`, from the ID of its one component
/// ([`super::Component::id`]). `None` for the view of a Rust release, which holds `rustc` and a standard library.
fn custom(view: &Path) -> Option<String> {
    match &crate::store::components_of(view)?[..] {
        [id] => Some(id.rsplit_once('-')?.0.to_owned()),
        _ => None,
    }
}

fn view_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Count files that only the selected views hold. A shared component stays until its last view goes.
pub(crate) fn paths(store: &Store, views: &[PathBuf]) -> io::Result<Vec<Vec<PathBuf>>> {
    let mut sets = Vec::new();
    for view in views {
        let ids = crate::store::components_of(view).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("missing component list for `{}`", view.display()),
            )
        })?;
        let mut paths = super::install::files_of(store, &ids)?;
        paths.insert(0, view.clone());
        sets.push(paths);
    }
    Ok(sets)
}

/// Protect the previous selection while a directory switch remains incomplete.
pub(crate) fn default_area(store: &Store) -> io::Result<&'static str> {
    Ok(if store.toolchains("default").try_exists()? {
        "default"
    } else {
        "switch/previous"
    })
}

/// Keep an explicitly retained view and the files that the offline installer verifies.
pub(crate) fn protect(store: &Store, roots: &mut crate::store::Roots) -> io::Result<()> {
    for area in ["retained", "running", default_area(store)?] {
        let entries = match std::fs::read_dir(store.toolchains(area)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let mut view = store.toolchains("sysroots").join(entry.file_name());
            if area == "running" {
                view.set_extension("");
                if !in_use(store, &view) {
                    continue;
                }
            }
            if !view_name(&view) || !view.is_dir() {
                continue;
            }
            let mut paths = super::held_by(store, std::slice::from_ref(&view));
            if custom(&view).is_none() {
                let digest = Sha256::of(&std::fs::read(view.join("lib/rustlib").join(MANIFEST))?);
                paths.push(store.manifest_path(&digest));
            }
            paths.push(view);
            for path in paths {
                if let Some(name) = store.item_at(None, &path) {
                    roots.hold(name, 0, true);
                }
            }
        }
    }
    Ok(())
}

/// A child can outlive the store operation that selected its compiler.
pub(crate) fn running(store: &Store, path: &Path) -> io::Result<crate::sys::fs::Lock> {
    let dir = store.toolchains("running");
    std::fs::create_dir_all(&dir)?;
    let file = crate::sys::fs::open_lock(
        &dir.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?)
            .with_extension("lock"),
    )?;
    file.try_lock_shared()?;
    Ok(file.into())
}

pub(crate) fn in_use(store: &Store, path: &Path) -> bool {
    crate::sys::fs::held(&store.toolchains("running").join(path.file_name().unwrap_or_default()))
}

/// Resolve the part of an immutable installation that remains after a component change.
/// Check the complete set against the installer record before accepting any path for removal.
pub(crate) fn subset(
    store: &Store,
    entry: &Installation,
    remove: &Selection,
) -> io::Result<(Vec<super::Component>, Vec<PathBuf>)> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the installed component set does not match the distribution",
        )
    };
    let bytes = std::fs::read(entry.path.join("lib/rustlib").join(MANIFEST))?;
    let document = crate::format::toml::parse(&bytes).map_err(|_| invalid())?;
    let mut all = Vec::new();
    let mut kept = Vec::new();
    let components = entry
        .components
        .iter()
        .map(|name| (name.as_str(), entry.host.as_str(), remove.components.contains(name)));
    let targets = entry
        .targets
        .iter()
        .map(|target| ("rust-std", target.as_str(), remove.std.contains(target)));
    for (name, target, drop) in components.chain(targets) {
        let get = |target| super::component(&document, name, target).map_err(|_| invalid());
        let component = get(target)?.or(get("*")?).ok_or_else(invalid)?;
        all.push(component.id());
        if !drop {
            kept.push(component);
        }
    }
    all.sort_unstable();
    if crate::store::components_of(&entry.path).as_ref() != Some(&all) {
        return Err(invalid());
    }
    kept.sort_by_cached_key(super::Component::id);
    let files = super::install::files_of(store, &kept.iter().map(super::Component::id).collect::<Vec<_>>())?;
    Ok((kept, files))
}
