//! Local toolchains: the sysroot that a machine key names, else the sysroot that rustup installed for the record of
//! `subrosa.lock`. Each step reads engine inputs, so a warm run verifies it with stats. subrosa runs no rustup proxy, finds
//! no toolchain through `PATH`, and otherwise installs the toolchain that `subrosa.lock` records.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use super::{MANIFEST, Origin, Selection, install};
use crate::{
    diagnostic::Diagnostic,
    engine::{
        Cx, Failure,
        inputs::{DirEntries, EnvOs, Home, PathKind, Probe, RealPath, has_entry, kind_value},
    },
    format::lock,
    project::config::Machine,
    sys::fs::EntryKind,
};

pub(crate) const RUSTC: &str = if cfg!(windows) { "rustc.exe" } else { "rustc" };

/// A toolchain on disk, before its probe.
pub(super) struct Located {
    pub origin: Origin,
    pub rustc: PathBuf,
    pub sysroot: PathBuf,
    /// Whether `lib/rustlib` holds the distribution manifest.
    pub manifest: bool,
    /// Whether `lib/rustlib` lists the installed components.
    pub components: bool,
}

/// Local toolchain selection. Uses machine key `toolchains.<name>` for the locked toolchain,
/// then the selected channel. An unset root channel defaults to `stable`. `None` when neither key has a value.
///
/// # Errors
///
/// SR2001 when the key names a directory with no toolchain.
pub(super) async fn local(cx: &mut Cx<'_>, selection: &Selection) -> Result<Option<Located>, Failure> {
    let channel = selection.channel.as_deref().unwrap_or("stable");
    for name in selection.pin.iter().map(named).chain([channel.to_owned()]) {
        let key = format!("toolchains.{name}");
        let Some(dir) = (*cx.get::<Machine>(&key).await?).clone().filter(|dir| !dir.is_empty()) else {
            continue;
        };
        let sysroot = PathBuf::from(&dir);
        let rustc = sysroot.join("bin").join(RUSTC);
        return match toolchain(cx, &sysroot, rustc, Origin::Local(name)).await? {
            Some(located) => Ok(Some(located)),
            None => Err(vec![
                Diagnostic::error("SR2001", format!("the machine key `{key}` names no toolchain"))
                    .note(format!("`{dir}` has no `lib/rustlib`")),
            ]),
        };
    }
    // A trial takes the sysroot of rustup with no lock record (overview §3.3, "Trial").
    if let (Some(sysroot), Some(host)) = (&selection.rustup, install::host()) {
        let name = sysroot.file_name().unwrap_or_default().to_string_lossy();
        let name = name.strip_suffix(&format!("-{host}")).unwrap_or(&name).to_owned();
        return toolchain(cx, sysroot, sysroot.join("bin").join(RUSTC), Origin::Local(name)).await;
    }
    Ok(None)
}

/// The sysroot of rustup that a trial takes for `selection` with no lock record: the one that the candidate order of
/// [`rustup`] gives for the release of `selected`, the sysroot that rustup selects for Cargo at the root. So the trial
/// takes the sysroot that a build takes after `sr import`, which records that release. `None` when `rustc` of `selected`
/// does not run or names no release, and when no candidate serves.
///
/// # Errors
///
/// The errors of the engine.
pub(crate) async fn trial(cx: &mut Cx<'_>, selected: &Path, selection: &Selection) -> Result<Option<PathBuf>, Failure> {
    // A `rustc` that does not run selects no sysroot, so its error drops: the trial locks as the import does.
    let Ok(verbose) = cx
        .get::<Probe>(&(selected.join("bin").join(RUSTC), vec!["-vV".into()]))
        .await
    else {
        return Ok(None);
    };
    let field = |name| super::field(&verbose, name);
    let release = field("release").and_then(|release| crate::format::semver::Version::parse(release).ok());
    let (Some(release), Some(commit), Some(date)) = (release, field("commit-hash"), field("commit-date")) else {
        return Ok(None);
    };
    // The candidate order reads no digest of the manifest.
    let pin = lock::Toolchain {
        channel: selection.channel.clone().unwrap_or_else(|| "stable".to_owned()),
        release,
        date: date.to_owned(),
        commit: commit.to_owned(),
        manifest: crate::digest::Sha256::of(b""),
    };
    let selection = Selection {
        pin: Some(pin),
        rustup: None,
        ..selection.clone()
    };
    let Some(located) = rustup(cx, &selection).await? else {
        return Ok(None);
    };
    // With no lock record, no channel manifest gives a library that the sysroot lacks.
    for target in &selection.std {
        if super::facts::borrowed(cx, &located.sysroot, target).await?.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(located.sysroot))
}

/// The toolchain of [`local`], else that of [`rustup`].
///
/// # Errors
///
/// The errors of [`local`] and of [`rustup`].
pub(super) async fn local_or_rustup(cx: &mut Cx<'_>, selection: &Selection) -> Result<Option<Located>, Failure> {
    match local(cx, selection).await? {
        Some(located) => Ok(Some(located)),
        None => rustup(cx, selection).await,
    }
}

/// The sysroot that rustup installed for the lock record of `selection`, when it holds `rustc`, the standard library of
/// the host, and each of the root `[toolchain]` `components`. A view gives a build the standard library of another target
/// that it lacks ([`super::paths`]). The candidates are the toolchain of the release, then
/// that of the channel of the record, then a stable `<major>.<minor>`, each for the host. So one release has one sysroot.
/// A candidate serves when its `rustc -vV` names the release, the commit, and the host of the record, and when rustup
/// installed it from a dist: a linked toolchain holds no distribution manifest. rustup rewrites that manifest, so its
/// digest never equals that of the record. A tool that the install gives by default, such as `rustfmt` or `clippy`,
/// turns no sysroot down, as the minimal profile of rustup installs none: a command that runs it fails (SR2005), as a
/// proxy of rustup fails. `None` without a record, a home of rustup, or a match. It never joins [`has_local`], which
/// keeps the record out of the lock.
///
/// # Errors
///
/// The errors of the engine.
pub(super) async fn rustup(cx: &mut Cx<'_>, selection: &Selection) -> Result<Option<Located>, Failure> {
    let (Some(pin), Some(host)) = (&selection.pin, install::host()) else {
        return Ok(None);
    };
    let key = ("RUSTUP_HOME".to_owned(), ".rustup".to_owned());
    let Some(home) = (*cx.get::<Home>(&key).await?).clone() else {
        return Ok(None);
    };
    let release = pin.release.to_string();
    let mut names = vec![named(pin), pin.channel.clone()];
    if pin.release.pre.is_empty() {
        names.push(format!("{}.{}", pin.release.major, pin.release.minor));
    }
    names.dedup();
    for name in names {
        let sysroot = home.join("toolchains").join(format!("{name}-{host}"));
        let rustc = sysroot.join("bin").join(RUSTC);
        if *cx.get::<PathKind>(&rustc).await? != Some(kind_value(EntryKind::File)) {
            continue;
        }
        // A part of the sysroot that does not read makes no candidate, so its error drops: the install serves the build.
        let Ok(Some(located)) = toolchain(cx, &sysroot, rustc, Origin::Local(name)).await else {
            continue;
        };
        if !(located.manifest && located.components) {
            continue;
        }
        // A `rustc` that does not run is no candidate, so its error drops: the install serves the build.
        let Ok(verbose) = cx.get::<Probe>(&(located.rustc.clone(), vec!["-vV".into()])).await else {
            continue;
        };
        let field = |name| super::field(&verbose, name);
        if (field("release"), field("commit-hash"), field("host"))
            != (Some(&*release), Some(&*pin.commit), Some(&*host))
        {
            continue;
        }
        let rustlib = sysroot.join("lib").join("rustlib");
        let Ok(listed) = cx.take(&rustlib.join("components")).await else {
            continue;
        };
        let listed = listed
            .as_deref()
            .map(|bytes| String::from_utf8_lossy(bytes))
            .unwrap_or_default();
        let [rustc, library, ..] = install::COMPONENTS;
        let mut parts = [rustc, library]
            .into_iter()
            .chain(selection.components.iter().map(String::as_str));
        if !parts.all(|part| holds(&listed, part, &host)) {
            continue;
        }
        return Ok(Some(located));
    }
    Ok(None)
}

/// Whether the component list `listed` of rustup holds `name` for `target`, or for no target. rustup also lists some
/// tools as `<name>-preview`.
fn holds(listed: &str, name: &str, target: &str) -> bool {
    let preview = format!("{name}-preview");
    (listed.lines()).any(|line| {
        [name, preview.as_str()].into_iter().any(|name| {
            let rest = line.strip_prefix(name);
            rest.is_some_and(|rest| rest.is_empty() || rest.strip_prefix('-') == Some(target))
        })
    })
}

/// Whether a machine key names a local toolchain for `selection`.
pub(crate) async fn has_local(cx: &mut Cx<'_>, selection: &Selection) -> Result<bool, Failure> {
    Ok(local(cx, selection).await?.is_some())
}

/// Rustup toolchain name for locked record `pin`. Releases use version numbers. Nightlies and betas use channel and
/// manifest date.
#[must_use]
pub fn named(pin: &lock::Toolchain) -> String {
    match pin.release.pre.as_str() {
        "" => pin.release.to_string(),
        pre if pre.starts_with("beta") => format!("beta-{}", pin.date),
        _ => format!("nightly-{}", pin.date),
    }
}

/// The first file `name` in an absolute directory of `PATH`, as a child that runs `name` finds it: its path there and
/// its real path.
///
/// # Errors
///
/// The failure of a read of `PATH` or of a real path.
pub(crate) async fn on_path(cx: &mut Cx<'_>, name: &OsStr) -> Result<Option<(PathBuf, PathBuf)>, Failure> {
    let path = cx.get::<EnvOs>(&"PATH".to_owned()).await?;
    for dir in std::env::split_paths(path.as_deref().unwrap_or_default()).filter(|dir| dir.is_absolute()) {
        let candidate = dir.join(name);
        if *cx.get::<PathKind>(&candidate).await? == Some(kind_value(EntryKind::File))
            && let Some(real) = (*cx.get::<RealPath>(&candidate).await?).clone()
        {
            return Ok(Some((candidate, real)));
        }
    }
    Ok(None)
}

/// The toolchain whose sysroot is `sysroot`, or `None` when it has no `lib/rustlib`.
async fn toolchain(
    cx: &mut Cx<'_>,
    sysroot: &Path,
    rustc: PathBuf,
    origin: Origin,
) -> Result<Option<Located>, Failure> {
    let dir = sysroot.join("lib").join("rustlib");
    let rustlib = cx.get::<DirEntries>(&dir).await?;
    if rustlib.is_none() {
        return Ok(None);
    }
    let rustlib = (dir.as_path(), &*rustlib);
    Ok(Some(Located {
        origin,
        rustc,
        sysroot: sysroot.to_path_buf(),
        manifest: has_entry(cx, rustlib, MANIFEST, EntryKind::File).await?,
        components: has_entry(cx, rustlib, "components", EntryKind::File).await?,
    }))
}
