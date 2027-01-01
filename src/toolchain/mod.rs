//! Toolchains: discovery, identity, and capabilities. Each fact is an engine query over inputs with
//! stamps, so a cold plan runs `rustc -vV` once and a warm plan runs nothing.

mod backend;
mod capability;
mod channel;
#[cfg(feature = "editor")]
pub(crate) mod collector;
mod discover;
mod facts;
mod install;
pub(crate) mod inventory;
pub(crate) mod lower;
pub(crate) mod portable;

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub(crate) use backend::{Backend, selected as selected_backends};
pub use capability::Capabilities;
pub(crate) use capability::{rustdoc_remap, unique_dwo};
pub use channel::{Archive, Archives, Component, component, manifest};
pub(crate) use channel::{current, published};
pub use discover::named as locked_rustup_name;
pub(crate) use discover::{RUSTC, has_local, trial as rustup_trial};
pub(crate) use facts::{ArtifactName, beside, probed, refused};
pub use facts::{Facts, Library, Sanitizer, Target};
#[cfg(feature = "editor")]
pub(crate) use install::no_dist;
pub(crate) use install::{Install, Release, Requested, Sysroot, Unpublished, absent, held, held_by, host, keep};
pub use lower::{Arg, Found, Lowering, Mode, Part, Sink, Symbol};

use crate::{
    diagnostic::Diagnostic,
    digest::{self, B3, Domain, Encoder, Sha256},
    engine::{
        Cx, Failure, Query, Value,
        inputs::{self, Digest, DirEntries, EnvOs, PathKind, Probe, RealPath, Tree, followed, kind_value, probe},
    },
    evidence::collected,
    format::{
        lock, native,
        semver::Version,
        state::{Decoder, Persist, Writer, persist},
    },
    source::Location,
    store::Store,
    sys::{fs::EntryKind, net::client::Net, rt},
};

/// The distribution manifest of a rustup toolchain, in `lib/rustlib`. It holds the digest of each component archive.
/// The channel manifest that rustup writes into `lib/rustlib` of each sysroot that it installs from a dist.
pub(crate) const MANIFEST: &str = "multirust-channel-manifest.toml";

/// Where a toolchain comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A local toolchain of this name: the sysroot that the machine key `toolchains.<name>` names, or that rustup
    /// installed from a dist as the toolchain `<name>-<host>`. subrosa reads it and never writes it.
    Local(String),
    /// subrosa installed the toolchain of this name that `subrosa.lock` records.
    Installed(String),
}

/// One toolchain: where it is, what it is, and what it can do.
#[derive(Clone, Debug)]
pub struct Toolchain {
    /// How discovery found it.
    pub origin: Origin,
    /// The absolute path of `rustc`.
    pub rustc: PathBuf,
    /// The sysroot: the directory that holds `bin` and `lib/rustlib`.
    pub sysroot: PathBuf,
    /// What it is.
    pub identity: Identity,
    /// The `release:` line of the identity. Its prerelease names the channel.
    pub release: Version,
    /// The `host:` line of the identity.
    pub host: String,
    /// What it can do.
    pub capabilities: Capabilities,
    /// The components of its sysroot that subrosa installed, sorted by ID. Empty for another toolchain.
    pub installed: Vec<Component>,
    /// The SHA-256 of the channel manifest of the lock when it names this toolchain. It gives each part of a view: each of
    /// `installed`, and each library that a sysroot of rustup lacks.
    pub manifest: Option<Sha256>,
}

impl Toolchain {
    /// Whether it uses the nightly or development channel, which accepts `#![feature]`.
    #[must_use]
    pub fn nightly(&self) -> bool {
        ["nightly", "dev"]
            .iter()
            .any(|channel| self.release.pre.as_str().starts_with(channel))
    }

    /// Its name in rustup, which installed it from a dist. `None` for another toolchain.
    fn rustup(&self) -> Option<std::path::Display<'_>> {
        let dist = matches!(self.identity.basis, Basis::Local { manifest: Some(_), .. });
        self.sysroot
            .file_name()
            .filter(|_| dist)
            .map(|name| Path::new(name).display())
    }

    /// The help for a part that the archive of a custom toolchain lacks. `None` for another toolchain.
    fn archive(&self) -> Option<String> {
        let custom = self.installed.iter().find(|component| component.whole)?;
        let (name, host) = (&custom.name, &custom.target);
        Some(format!(
            "name an archive that holds it in `[toolchains.{name}.archives.{host}]`"
        ))
    }

    /// SR2003 for the standard library of `target`, which it lacks. Where Rust has none `published`, subrosa lacks the
    /// sources of one.
    fn lacks(&self, target: &str, published: bool) -> Diagnostic {
        let (Origin::Installed(name) | Origin::Local(name)) = &self.origin;
        let help = match self.rustup() {
            Some(toolchain) if published => format!("run `rustup target add {target} --toolchain {toolchain}`"),
            Some(toolchain) => {
                format!("run `rustup component add rust-src --toolchain {toolchain}`, and subrosa builds the library")
            }
            None => (self.archive())
                .unwrap_or_else(|| format!("install it, or `rust-src`, in the sysroot `{}`", self.sysroot.display())),
        };
        let message = format!("the toolchain `{name}` has no standard library for `{target}`");
        Diagnostic::error("SR2003", message).help(help)
    }

    /// The key of its fact collector and the real path of the library, which the loader reports. `None` while the store
    /// holds none, and no check then collects facts. Only a reader of facts builds one (`collector::fetch`).
    pub(crate) async fn collector(&self, cx: &mut Cx<'_>) -> Result<Option<(B3, PathBuf)>, Failure> {
        let Some(store) = cx.store().map(|store| Store::new(store.to_path_buf())) else {
            return Ok(None);
        };
        let key = collected::key(&self.identity.digest());
        let library = store.toolchains(&collected::file(&key));
        store.hold(&library);
        let library = cx.get::<RealPath>(&library).await?;
        Ok((*library).clone().map(|library| (key, library)))
    }
}

/// Whether the predicate `atom` of rustversion holds for a compiler of `release`, as rustversion 1.0.23 decides it:
/// `stable`, `beta`, or `nightly` (also a development compiler), `stable(<release>)` of one stable
/// release, `since(<release>)` from a release on, of any channel, and `before(<release>)` before it. A release is
/// `1.<minor>`, or `1.<minor>.<patch>` for one patch. A date is `<year>-<month>-<day>`, which `date` gives for a
/// nightly: the `commit-date` of `rustc -vV`, which `rustc --version` names too. `nightly(<date>)` holds on a nightly of
/// that date. `since(<date>)` holds on a nightly of that date or later, and on a development compiler, which is a
/// nightly with no date. `before(<date>)` holds on a stable or beta compiler, and on an earlier nightly. `None` for
/// another form.
#[must_use]
pub fn rustversion(atom: &str, release: &Version, date: Option<&str>) -> Option<bool> {
    let pre = release.pre.as_str();
    let channel = match pre.split('.').next().unwrap_or_default() {
        "" => "stable",
        "beta" => "beta",
        _ => "nightly",
    };
    // A date, as rustversion reads it: a year below 3000, a month to 12, and a day to 31.
    let day = |text: &str| -> Option<(u64, u64, u64)> {
        let mut parts = text.split('-').map(str::parse::<u64>);
        let parsed = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?);
        (parts.next().is_none() && parsed.0 < 3000 && parsed.1 <= 12 && parsed.2 <= 31).then_some(parsed)
    };
    let nightly = date
        .filter(|_| channel == "nightly" && !pre.starts_with("dev"))
        .and_then(day);
    // `1.<minor>` or `1.<minor>.<patch>`: the minor and the patch.
    let bound = |text: &str| -> Option<(u64, Option<u64>)> {
        let (minor, patch) = match text.strip_prefix("1.")?.split_once('.') {
            Some((minor, patch)) => (minor, Some(patch.parse().ok()?)),
            None => (text.strip_prefix("1.")?, None),
        };
        Some((minor.parse().ok()?, patch))
    };
    let since = |(minor, patch): (u64, Option<u64>)| (release.minor, release.patch) >= (minor, patch.unwrap_or(0));
    let argument = |name: &str| atom.strip_prefix(name)?.strip_prefix('(')?.strip_suffix(')');
    match atom {
        "stable" | "beta" | "nightly" => Some(atom == channel),
        _ => {
            if let Some(stable) = argument("stable") {
                let (minor, patch) = bound(stable)?;
                return Some(
                    channel == "stable" && release.minor == minor && patch.is_none_or(|patch| release.patch == patch),
                );
            }
            if let Some(date) = argument("nightly") {
                return day(date).map(|date| nightly == Some(date));
            }
            let dated = |text: &str| {
                let date = day(text)?;
                Some(match (channel, nightly) {
                    ("nightly", Some(nightly)) => nightly >= date,
                    ("nightly", None) => true,
                    _ => false,
                })
            };
            if let Some(release) = argument("since") {
                return bound(release).map(since).or_else(|| dated(release));
            }
            let before = argument("before")?;
            bound(before)
                .map(|bound| !since(bound))
                .or_else(|| dated(before).map(|since| !since))
        }
    }
}

/// Project toolchain selection. Uses root `[toolchain] channel`, defaulting to `stable`, and the lock
/// record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// `[toolchain] channel`.
    pub channel: Option<String>,
    /// The record of the build toolchain in `subrosa.lock`. subrosa installs the toolchain that it names,
    /// unless a machine key names a local toolchain for it, or rustup holds it.
    pub pin: Option<lock::Toolchain>,
    /// The custom toolchain that `channel` names. It has no `pin`, because the manifest names each archive. subrosa installs
    /// it, unless a machine key names a local toolchain for it.
    pub custom: Option<Custom>,
    /// The targets of the root `[toolchain]` `targets` and `std`, sorted. A trial, which has no lock record, takes a
    /// sysroot of rustup only with the standard library of each.
    pub std: Vec<String>,
    /// The root `[toolchain]` `components`, sorted, which a sysroot of rustup must hold too.
    pub components: Vec<String>,
    /// The sysroot that rustup installed for the release that rustup selects for a trial (overview §3.3, "Trial"),
    /// which the trial takes with no lock record. `None` for a native root.
    pub rustup: Option<PathBuf>,
}

/// A custom toolchain: a build of rustc that no dist of Rust holds, such as that of a vendor of a virtual machine. The
/// root `[toolchains.<name>]` pins it, and a lock domain selects it by its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Custom {
    /// The release of its `rustc`, with no suffix such as `-dev`.
    pub release: Version,
    /// The archive of its sysroot for each host, by the triple of the host.
    pub archives: Vec<(String, Archive)>,
}

impl Selection {
    /// The release of its compiler that the lock or the manifest names.
    pub(crate) fn release(&self) -> Option<&Version> {
        let custom = || self.custom.as_ref().map(|custom| &custom.release);
        self.pin.as_ref().map(|pin| &pin.release).or_else(custom)
    }
}

/// The toolchain of a selection, with the facts of its host and of one target.
#[derive(Debug)]
pub(crate) struct Platform {
    pub(crate) toolchain: Value<Toolchain>,
    pub(crate) host: Value<Facts>,
    pub(crate) target: Value<Facts>,
}

/// The platform of `selection` for `target`, the host when `None`. The target takes the facts of `sanitizer`, and the
/// host none.
pub(crate) async fn platform(
    cx: &mut Cx<'_>,
    selection: Selection,
    (target, sanitizer): (Option<&str>, Option<Sanitizer>),
) -> Result<Platform, Failure> {
    let toolchain = cx.get::<Find>(&selection).await?;
    let host = cx
        .get::<Target>(&(selection.clone(), toolchain.host.clone(), None))
        .await?;
    let triple = target.unwrap_or(&toolchain.host).to_owned();
    let target = cx.get::<Target>(&(selection, triple, sanitizer)).await?;
    Ok(Platform {
        toolchain,
        host,
        target,
    })
}

/// The `rustc` and the sysroot of a build of `toolchain` for targets of the facts `targets`, with the installed `tools`.
/// The view of an installed toolchain holds the standard library of each target, `tools`, and each component of
/// [`Install`] other than the standard library of the host. A toolchain of rustup gives its own sysroot, and a view of it
/// when a library of `targets` or `tools` is not there.
///
/// # Errors
///
/// The failure of the view.
pub(crate) async fn paths<'f>(
    cx: &mut Cx<'_>,
    toolchain: &Toolchain,
    targets: impl Iterator<Item = &'f Facts>,
    tools: &[Component],
) -> Result<(PathBuf, PathBuf), Failure> {
    let installed = toolchain
        .installed
        .iter()
        .filter(|component| component.name != "rust-std");
    let libraries = targets.filter_map(|facts| facts.library.as_ref()?.component.clone());
    let set = (installed.cloned().chain(libraries)).chain(tools.iter().cloned());
    let view = view(cx, toolchain, set.collect()).await?;
    Ok((
        view.join("bin").join(toolchain.rustc.file_name().unwrap_or_default()),
        view,
    ))
}

/// The sysroot of `toolchain` with the components `set`: its own with none of them.
async fn view(cx: &mut Cx<'_>, toolchain: &Toolchain, mut set: Vec<Component>) -> Result<PathBuf, Failure> {
    if set.is_empty() {
        return Ok(toolchain.sysroot.clone());
    }
    set.sort_by_cached_key(Component::id);
    set.dedup();
    let base = match toolchain.origin {
        Origin::Installed(_) => None,
        Origin::Local(_) => {
            let listed = toolchain.sysroot.join("lib/rustlib/components");
            let mut e = Encoder::new(Domain::Toolchain);
            e.digest(&toolchain.identity.digest());
            e.option(cx.get::<Digest>(&listed).await?.as_ref().as_ref(), |e, listed| {
                e.digest(listed)
            });
            Some((toolchain.sysroot.clone(), e.finish()))
        }
    };
    Ok((*cx.get::<Sysroot>(&(base, toolchain.manifest, set)).await?).clone())
}

/// The workspace of the standard library in a sysroot, which `rust-src` holds.
pub(crate) fn library_dir() -> PathBuf {
    ["lib", "rustlib", "src", "rust", "library"].iter().collect()
}

/// The sysroot whose standard library is in `dir`.
pub(crate) fn sysroot_of(dir: &Path) -> Option<&Path> {
    dir.ends_with(library_dir()).then(|| dir.ancestors().nth(5)).flatten()
}

/// The sysroot of `toolchain` with the sources of its standard library: its own when it holds them, else a view with
/// the `rust-src` of the channel manifest of the lock. `host` gives the library of the build scripts there.
///
/// # Errors
///
/// SR2003 for `target`, whose library the toolchain lacks, when no `rust-src` is there, and when Rust publishes that
/// library: it can hold `std`, which no build of these sources gives.
pub(crate) async fn sources(
    cx: &mut Cx<'_>,
    (selection, toolchain): (&Selection, &Toolchain),
    (host, target): (&Facts, &str),
) -> Result<PathBuf, Failure> {
    if facts::listed(cx, &toolchain.sysroot, target).await? {
        return Err(vec![toolchain.lacks(target, true)]);
    }
    let tools: Vec<_> = rust_src(cx, (selection, toolchain), target)
        .await?
        .into_iter()
        .collect();
    Ok(paths(cx, toolchain, std::iter::once(host), &tools).await?.1)
}

/// The `rust-src` of the channel manifest of the lock, for the library of `target`. `None` when the sysroot of
/// `toolchain` holds the sources. The errors are those of [`sources`].
async fn rust_src(
    cx: &mut Cx<'_>,
    (selection, toolchain): (&Selection, &Toolchain),
    target: &str,
) -> Result<Option<Component>, Failure> {
    let alloc = toolchain.sysroot.join(library_dir()).join("alloc/Cargo.toml");
    if cx.get::<PathKind>(&alloc).await?.is_some() {
        return Ok(None);
    }
    let (Origin::Installed(name) | Origin::Local(name)) = &toolchain.origin;
    match &selection.pin {
        Some(pin) if toolchain.manifest.is_some() && crate::resolve::dist(cx).await?.is_some() => {
            let sources = install::published(cx, pin, &[("rust-src", "*")]).await?.pop().flatten();
            sources
                .map(Some)
                .ok_or_else(|| vec![install::lacks(name, "rust-std", target)])
        }
        _ => Err(vec![toolchain.lacks(target, false)]),
    }
}

/// A part of a toolchain beside `rustc`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    /// The file or directory in a local sysroot.
    Local(PathBuf),
    /// The component that subrosa installs from the channel manifest of the lock. The view of a build that takes it holds
    /// `rustc` too, because each tool links the library of `rustc`.
    Installed(Component),
}

/// The part `path` of `toolchain`, which `selection` selects: `path` below a local sysroot, else the component
/// `component` of `target` in the channel manifest of the lock.
///
/// # Errors
///
/// SR2005 for a toolchain that has none. Its help for a sysroot that rustup installed, which holds the channel manifest
/// of rustup, gives both the managed tool and the command that adds the component to rustup.
pub(crate) async fn tool(
    cx: &mut Cx<'_>,
    (selection, toolchain): (&Selection, &Toolchain),
    (component, target, path): (&str, &str, &Path),
) -> Result<Tool, Failure> {
    let no = |name: &str, help: String| {
        let message = format!("the toolchain `{name}` has no `{component}`");
        vec![Diagnostic::error("SR2005", message).help(help)]
    };
    let (true, Some(pin)) = (
        toolchain.installed.iter().any(|installed| installed.name == "rustc"),
        &selection.pin,
    ) else {
        let path = toolchain.sysroot.join(path);
        if cx.get::<inputs::PathKind>(&path).await?.is_some() {
            return Ok(Tool::Local(path));
        }
        let name = match &toolchain.origin {
            // A Rust release that subrosa installed has a `pin`, so this is a custom toolchain.
            Origin::Installed(name) => name.clone(),
            Origin::Local(_) => toolchain.sysroot.display().to_string(),
        };
        let help = match toolchain.rustup() {
            Some(dir) => {
                let tool = if component == "clippy" {
                    "cargo-clippy"
                } else {
                    component
                };
                format!(
                    "run `rustup component add {component} --toolchain {dir}` or use `sr toolchain run {tool} -- <args>` for a managed copy"
                )
            }
            None => (toolchain.archive()).unwrap_or_else(|| format!("install its `{component}` component")),
        };
        return Err(no(&name, help));
    };
    let published = install::published(cx, pin, &[(component, target)]).await?;
    match published.into_iter().next() {
        Some(Some(installed)) => Ok(Tool::Installed(installed)),
        _ => Err(no(
            &discover::named(pin),
            format!("install its `{component}` component"),
        )),
    }
}

/// The `rustfmt` of `toolchain`, which `selection` selects: that of its sysroot, which holds the `rustfmt` of
/// [`Install`] for a toolchain that subrosa installs.
///
/// # Errors
///
/// SR2005 for a toolchain that has none, and each error of the read of the channel manifest.
pub(crate) async fn rustfmt(cx: &mut Cx<'_>, selection: &Selection, toolchain: &Toolchain) -> Result<PathBuf, Failure> {
    let path = Path::new("bin").join(format!("rustfmt{}", std::env::consts::EXE_SUFFIX));
    match tool(cx, (selection, toolchain), ("rustfmt", &toolchain.host, &path)).await? {
        Tool::Local(path) => Ok(path),
        Tool::Installed(_) => Ok(toolchain.sysroot.join(path)),
    }
}

/// Resolve declared components and the runtime libraries of additional targets for a view. A toolchain of rustup takes
/// only each library that it lacks, because it holds each declared component ([`discover::rustup`]).
///
/// # Errors
///
/// SR2003 for a target whose standard library the manifest lacks, SR2001 for another component that it lacks, and each
/// error of the read of the manifest.
pub(crate) async fn declared<'a>(
    cx: &mut Cx<'_>,
    (selection, toolchain): (&Selection, &Toolchain),
    settings: Option<&'a crate::project::Toolchain>,
    targets: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<Component>, Failure> {
    let Some(pin) = selection.pin.as_ref().filter(|_| toolchain.manifest.is_some()) else {
        return Ok(Vec::new());
    };
    let std = settings.into_iter().flat_map(|s| s.std.iter().map(String::as_str));
    let (name, components) = match &toolchain.origin {
        Origin::Installed(name) => (name, settings.map_or(&[][..], |s| &s.components)),
        Origin::Local(name) => (name, &[][..]),
    };
    let mut supplied = Vec::new();
    for target in std.chain(targets) {
        if facts::supplied(cx, toolchain, portable::split(target)?.0).await? {
            supplied.push(target);
        }
    }
    extras(cx, pin, name, &toolchain.host, supplied.into_iter(), components).await
}

/// Resolve each target library and requested tool before installing any of them.
async fn extras<'a>(
    cx: &mut Cx<'_>,
    pin: &lock::Toolchain,
    name: &str,
    host: &str,
    std: impl Iterator<Item = &'a str>,
    components: &[String],
) -> Result<Vec<Component>, Failure> {
    let mut wanted = Vec::with_capacity(std.size_hint().0 + components.len() * 2);
    for target in std {
        let triple = portable::split(target)?.0;
        if wanted.contains(&("rust-std", triple)) {
            continue;
        }
        wanted.push(("rust-std", triple));
        if triple != host && portable::mingw(triple) {
            wanted.push(("rust-mingw", triple));
        }
    }
    if wanted.is_empty() && components.is_empty() {
        return Ok(Vec::new());
    }
    let libraries = wanted.len();
    for component in components {
        wanted.extend([(component.as_str(), host), (component.as_str(), "*")]);
    }
    let mut published = install::published(cx, pin, &wanted).await?.into_iter();
    let mut found = Vec::with_capacity(libraries + components.len());
    for &(component, target) in &wanted[..libraries] {
        let library = published.next().flatten();
        found.push(library.ok_or_else(|| vec![install::lacks(name, component, target)])?);
    }
    for component in components {
        found.push(host_archive(&mut published).ok_or_else(|| vec![install::lacks(name, component, host)])?);
    }
    Ok(found)
}

/// Consume both entries of a requested tool. Prefer the host archive over a target-independent one.
fn host_archive(parts: &mut impl Iterator<Item = Option<Component>>) -> Option<Component> {
    let host = parts.next().flatten();
    let untargeted = parts.next().flatten();
    host.or(untargeted)
}

/// The note and the help of a failed run whose standard error `stderr` shows that rustc found no standard library of a
/// target (E0463: "the `<target>` target may not be installed") that the view `sysroot` lacks. For a toolchain that
/// subrosa installs, `std` holds the targets of the root `[toolchain] std`, and the help gives the line that adds each
/// such target to them. For another toolchain, `std` is `None`, and the help names the sysroot.
pub(crate) fn lacked_std(
    stderr: impl std::io::Read,
    sysroot: &Path,
    std: Option<&[String]>,
) -> Option<(String, String)> {
    use std::io::BufRead as _;
    let mut lacked: Vec<String> = Vec::new();
    for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
        let named = (line.split_once("the `")).and_then(|(_, rest)| rest.split_once("` target may not be installed"));
        let Some((target, _)) = named else { continue };
        if !lacked.iter().any(|known| known == target) && !sysroot.join("lib/rustlib").join(target).is_dir() {
            lacked.push(target.to_owned());
        }
    }
    if lacked.is_empty() {
        return None;
    }
    let named: Vec<String> = lacked.iter().map(|target| format!("`{target}`")).collect();
    let named = named.join(", ");
    let note = format!("rustc found no standard library of {named}, and the toolchain of the build holds none");
    let help = match std {
        Some(std) => {
            let listed: Vec<String> = (std.iter().chain(&lacked))
                .map(|target| format!("\"{target}\""))
                .collect();
            format!(
                "set `std = [{}]` in `[toolchain]` of the root `subrosa.toml`",
                listed.join(", ")
            )
        }
        None => format!(
            "install the standard library of {named} in the sysroot `{}`",
            sysroot.display()
        ),
    };
    Some((note, help))
}

/// Stored components of `toolchain` for `selection`, needed by host builds, by builds for `targets`, and by the
/// components that `settings` declares ([`declared`]). Includes each component of
/// [`Install`] and each standard library from the lock-pinned manifest. Runs no `rustc` (`sr fetch`). Gives their
/// count: none for a toolchain of rustup that lacks no library.
///
/// # Errors
///
/// SR2003 for a target whose standard library the manifest lacks, and each error of [`declared`] and of the install.
pub(crate) async fn acquire(
    cx: &mut Cx<'_>,
    (selection, toolchain): (&Selection, &Toolchain),
    settings: Option<&crate::project::Toolchain>,
    targets: &[&str],
) -> Result<usize, Failure> {
    let mut set = toolchain.installed.clone();
    let mut published = Vec::with_capacity(targets.len());
    for &target in targets {
        let triple = portable::split(target)?.0;
        // A build makes the library of a target for which Rust publishes none.
        if facts::library(cx, selection, triple).await?.is_none()
            && !facts::listed(cx, &toolchain.sysroot, triple).await?
        {
            set.extend(rust_src(cx, (selection, toolchain), triple).await?);
        } else {
            published.push(target);
        }
    }
    set.extend(declared(cx, (selection, toolchain), settings, published).await?);
    set.sort_by_cached_key(Component::id);
    set.dedup();
    let count = set.len();
    view(cx, toolchain, set).await?;
    Ok(count)
}

/// The install of the toolchain that an operation starts beside its plan. While it runs, `Find` waits for its end,
/// and the plan starts with a walk that needs no fact of the toolchain. It ends when its sender drops.
#[derive(Debug)]
pub(crate) struct Installing(pub(crate) Option<rt::Receiver<()>>);

/// Install the default components alongside planning. Probe the compiler early when these components complete the view.
///
/// # Errors
///
/// Each error of the install, and SR2002 for a probe that fails.
pub(crate) async fn prepare(
    runtime: &rt::Context,
    (net, store, dist): (&Net, &Store, &Location),
    (manifest, components): (Option<Sha256>, &[Component]),
    counts: &crate::engine::Counts,
) -> Result<(), Failure> {
    // Let the default downloads establish the link rate before choosing the archives of additional tools.
    // Find builds and verifies the complete view once. A speculative view would also verify every source file twice.
    let Some(manifest) = manifest else {
        let parent = store.toolchains("components");
        let missing: Vec<_> = components
            .iter()
            .filter(|part| !parent.join(part.id()).is_file())
            .collect();
        let jobs = missing
            .iter()
            .map(|part| install::install(runtime, (net, store, dist), (part, missing.len()), counts));
        for result in rt::all(jobs.collect()).await {
            result.map_err(|error| vec![error])?;
        }
        return Ok(());
    };
    let (view, _) = install::view(runtime, (net, store, dist), (None, Some(manifest), components), counts).await?;
    let rustc = view.join("bin").join(discover::RUSTC);
    let noted = crate::sys::fs::metadata(&rustc)
        .ok()
        .map(|metadata| (store.root().to_path_buf(), metadata.tuple));
    let verbose = probe(runtime, &rustc, &["-vV".into()], noted.clone()).await?;
    let host = (verbose.lines())
        .find_map(|line| line.strip_prefix("host: "))
        .unwrap_or_default();
    probe(runtime, &rustc, &facts::arguments(host), noted).await?;
    Ok(())
}

/// Xcode tools on macOS: the `clang` and the `clang++` behind the launchers `/usr/bin/cc` and `/usr/bin/c++`, the SDK of
/// macOS, and the developer directory of them. A link takes them with no search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Xcode {
    pub(crate) clang: PathBuf,
    pub(crate) clangxx: PathBuf,
    pub(crate) sdk: PathBuf,
    pub(crate) developer: PathBuf,
    /// The `DEVELOPER_DIR` of the user, which selects `developer`. A build script gets it, so its `xcrun` selects the
    /// same directory, as under Cargo.
    pub(crate) selected: Option<PathBuf>,
}

/// The tools of Xcode, as `xcrun` finds them: `None` on another host, with no developer directory, or with no tool or no
/// SDK of macOS there. Each fact comes from the files of the developer directory, which a traced run reads too, so no
/// program starts: `/usr/bin/xcrun`, `/usr/bin/env`, and `/bin/sh` are SIP programs, which load no tracer. Each tool is
/// that of the default toolchain of Xcode, else that of the Command Line Tools ([`DEVELOPER_TOOLS`]).
pub(crate) async fn xcode(cx: &mut Cx<'_>) -> Result<Option<Xcode>, Failure> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let Some(developer) = developer(cx).await? else {
        return Ok(None);
    };
    let mut tools = Vec::with_capacity(2);
    for tool in ["clang", "clang++"] {
        let mut found = None;
        for dir in DEVELOPER_TOOLS {
            let path = developer.join(dir).join(tool);
            if *cx.get::<PathKind>(&path).await? == Some(kind_value(EntryKind::File)) {
                found = Some(path);
                break;
            }
        }
        let Some(path) = found else {
            return Ok(None);
        };
        tools.push(path);
    }
    let Some((sdk, _)) = sdk(cx, &developer).await? else {
        return Ok(None);
    };
    let selected = (*cx.get::<EnvOs>(&DEVELOPER_DIR.to_owned()).await?).clone();
    let [clang, clangxx] = <[PathBuf; 2]>::try_from(tools).unwrap_or_default();
    Ok(Some(Xcode {
        clang,
        clangxx,
        sdk,
        developer,
        selected: selected.map(PathBuf::from),
    }))
}

/// The variable that selects the developer directory, as `xcrun` reads it.
pub(crate) const DEVELOPER_DIR: &str = "DEVELOPER_DIR";

/// The `xcrun` of the host, a SIP program: it loads no tracer, so no record holds what it read.
pub(crate) const XCRUN: &str = "/usr/bin/xcrun";

/// The variable that names the cache of [`XCRUN`], and the name of that cache in the temporary directory that macOS gives
/// the user. An answer in it selects the program that a tool of `/usr/bin` starts. So no code of a dependency writes a
/// cache that another process reads.
pub(crate) const XCRUN_DB: &str = "xcrun_db";

/// The name of the SDK of macOS, as `xcrun --sdk` takes it.
pub(crate) const MACOSX: &str = "macosx";

/// Whether [`XCRUN`] with the arguments `args` after its name only prints the path or the version of the SDK of macOS.
/// `--sdk` names the SDK, so `SDKROOT` and `TOOLCHAINS` do not change the answer. Each other query, and each tool
/// that `xcrun` runs, gives `false`.
pub(crate) fn asks_sdk(args: &[Vec<u8>]) -> bool {
    let query = |arg: &[u8]| matches!(arg, b"--show-sdk-path" | b"--show-sdk-version");
    let sdk = |args: &[Vec<u8>]| *args == [b"--sdk".as_slice(), MACOSX.as_bytes()];
    match args {
        [first, rest @ ..] if query(first) => sdk(rest),
        [rest @ .., last] => query(last) && sdk(rest),
        [] => false,
    }
}

/// The digest of what [`XCRUN`] answers about the SDK `name` ([`asks_sdk`]): the path and the version of the SDK of
/// macOS in the developer directory that `DEVELOPER_DIR`, else `xcode-select`, selects. `None` for another name, and
/// with no such SDK. The answer comes from the files that `xcrun` reads for it, so no program starts.
pub(crate) async fn sdk_answer(cx: &mut Cx<'_>, name: &OsStr) -> Result<Option<B3>, Failure> {
    if !cfg!(target_os = "macos") || name != MACOSX {
        return Ok(None);
    }
    let Some(developer) = developer(cx).await? else {
        return Ok(None);
    };
    let sdk = sdk(cx, &developer).await?;
    Ok(sdk.map(|(path, version)| B3::of(&[path.as_os_str().as_encoded_bytes(), b"\0", version.as_bytes()].concat())))
}

/// The directories of the tools of a developer directory, in the order in which `xcrun` searches them: the default
/// toolchain of Xcode, then those of the Command Line Tools.
pub(crate) const DEVELOPER_TOOLS: [&str; 2] = ["Toolchains/XcodeDefault.xctoolchain/usr/bin", "usr/bin"];

/// The link that `xcode-select --switch` writes, to the developer directory that it selects.
const SELECTED: &str = "/var/db/xcode_select_link";

/// The developer directories that serve with no selection, in their order.
pub(crate) const DEVELOPERS: [&str; 2] = [
    "/Applications/Xcode.app/Contents/Developer",
    "/Library/Developer/CommandLineTools",
];

/// The developer directory, as `xcrun` selects it. `DEVELOPER_DIR` comes first, where an app bundle names its
/// `Contents/Developer`. Then comes the selection of `xcode-select`, the link `/var/db/xcode_select_link`. Then comes
/// Xcode in `/Applications`, then the Command Line Tools. `None` with none of them.
async fn developer(cx: &mut Cx<'_>) -> Result<Option<PathBuf>, Failure> {
    let dir = Some(kind_value(EntryKind::Dir));
    if let Some(given) = (*cx.get::<EnvOs>(&DEVELOPER_DIR.to_owned()).await?).clone() {
        let given = PathBuf::from(given);
        let bundled = given.join("Contents/Developer");
        return Ok(Some(match *cx.get::<PathKind>(&bundled).await? == dir {
            true => bundled,
            false => given,
        }));
    }
    if let Some(selected) = (*cx.get::<RealPath>(&PathBuf::from(SELECTED)).await?).clone() {
        return Ok(Some(selected));
    }
    for default in DEVELOPERS.map(PathBuf::from) {
        if *cx.get::<PathKind>(&default).await? == dir {
            return Ok(Some(default));
        }
    }
    Ok(None)
}

/// The directories of the SDKs of macOS in a developer directory: that of Xcode, then that of the Command Line Tools.
const SDKS: [&str; 2] = ["Platforms/MacOSX.platform/Developer/SDKs", "SDKs"];

/// The SDK of macOS in `developer`, as `xcrun --show-sdk-path --sdk macosx` names it, with its version, as `xcrun
/// --show-sdk-version --sdk macosx` prints it: the SDK `MacOSX.sdk` of the platform of Xcode, else of the Command
/// Line Tools, by the name of its version (`MacOSX<version>.sdk`) when that name is there. The version is the
/// `Version` of its `SDKSettings.json`.
async fn sdk(cx: &mut Cx<'_>, developer: &Path) -> Result<Option<(PathBuf, String)>, Failure> {
    for dir in SDKS {
        let dir = developer.join(dir);
        let default = dir.join("MacOSX.sdk");
        let Some(settings) = cx.take(&default.join("SDKSettings.json")).await? else {
            continue;
        };
        let Some(version) = sdk_version(&settings) else {
            continue;
        };
        let named = dir.join(format!("MacOSX{version}.sdk"));
        let found = *cx.get::<PathKind>(&named).await? == Some(kind_value(EntryKind::Dir));
        return Ok(Some((if found { named } else { default }, version)));
    }
    Ok(None)
}

/// The developer directory that the environment of this process selects, as [`developer`] finds the one of a build. No
/// engine runs in a process that starts a tool in place of its launcher.
#[cfg(target_os = "macos")]
pub(crate) fn selected() -> Option<PathBuf> {
    if let Some(given) = std::env::var_os(DEVELOPER_DIR).filter(|given| !given.is_empty()) {
        let given = PathBuf::from(given);
        let bundled = given.join("Contents/Developer");
        return Some(if bundled.is_dir() { bundled } else { given });
    }
    let default = || DEVELOPERS.map(PathBuf::from).into_iter().find(|dir| dir.is_dir());
    std::fs::read_link(SELECTED).ok().or_else(default)
}

/// The SDK that a launcher gives its tool when `SDKROOT` names none: the one of the release of this macOS, from
/// `developer` or else from the Command Line Tools, and else the default SDK of `developer`. The release comes from the
/// file that the launcher reads, so the trace of the start holds it. `None` with no SDK in `developer`.
#[cfg(target_os = "macos")]
pub(crate) fn implicit_sdk(developer: &Path) -> Option<PathBuf> {
    let system = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    let (_, version) = system.split_once("<key>ProductVersion</key>")?;
    let release: Vec<&str> = version.split(['<', '>']).nth(2)?.split('.').take(2).collect();
    let release = release.join(".");
    let default = (SDKS.iter().map(|dir| developer.join(dir).join("MacOSX.sdk"))).find(|sdk| sdk.is_dir())?;
    let tools = Path::new("/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk");
    for sdk in [default.as_path(), tools] {
        let settings = std::fs::read(sdk.join("SDKSettings.json")).unwrap_or_default();
        if sdk_version(&settings).as_ref() == Some(&release) {
            return Some(sdk.to_owned());
        }
        let named = sdk.with_file_name(format!("MacOSX{release}.sdk"));
        if named.is_dir() {
            return Some(named);
        }
    }
    Some(default)
}

/// The value of the key `Version` of the object of the SDK settings `settings`, when it is a string.
fn sdk_version(settings: &[u8]) -> Option<String> {
    use crate::format::json::{Event, Reader};
    let mut reader = Reader::new(settings).ok()?;
    if reader.next_event().ok()? != Some(Event::ObjectStart) {
        return None;
    }
    while let Ok(Some(Event::Key(key))) = reader.next_event() {
        if key.is("Version") {
            return reader.next_string();
        }
        reader.skip_value().ok()?;
    }
    None
}

/// What a toolchain is: equal identities mean equal compilers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The output of `rustc -vV`.
    pub verbose: String,
    /// What else it rests on.
    pub basis: Basis,
}

/// What the identity of a toolchain rests on, beside the output of `rustc -vV`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Basis {
    /// subrosa installed it: the SHA-256 of the gzip archive of its `rustc`, which its channel manifest names, or of the
    /// archive of a custom toolchain.
    Installed(Sha256),
    /// A local toolchain: the digest of its `rustc` binary, and of its distribution manifest. With no
    /// manifest, no other machine can name it, so only this machine can trust it.
    Local {
        /// The digest of the `rustc` binary. With no manifest, it also covers the libraries of the compiler and
        /// `lib/rustlib/<host>`, which holds its linker.
        binary: B3,
        /// The digest of the distribution manifest.
        manifest: Option<B3>,
        /// The SHA-256 of the gzip archive of its `rustc`, when the sysroot holds the files that rustup installed from it.
        archive: Option<Sha256>,
    },
}

impl Identity {
    /// The value of the line `name: value` of `rustc -vV`.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&str> {
        field(&self.verbose, name)
    }

    /// The digest of the identity, for a key: equal digests mean equal compilers. The key of a Rust release uses its host,
    /// its commit, and the archive of its `rustc`. So it is one key from subrosa and from rustup, and it includes no path.
    pub(crate) fn digest(&self) -> B3 {
        match &self.basis {
            Basis::Installed(archive)
            | Basis::Local {
                archive: Some(archive), ..
            } => {
                let mut e = Encoder::new(Domain::Toolchain);
                e.str(self.field("host").unwrap_or_default());
                e.str(self.field("commit-hash").unwrap_or_default());
                e.bytes(archive.as_bytes());
                e.finish()
            }
            Basis::Local {
                binary,
                manifest,
                archive: None,
            } => {
                let mut e = Encoder::new(Domain::Fingerprint);
                e.str(&self.verbose);
                e.digest(binary);
                e.option(manifest.as_ref(), |e, manifest| e.digest(manifest));
                e.finish()
            }
        }
    }
}

/// The value of the line `name: value` of the output `verbose` of `rustc -vV`.
fn field<'v>(verbose: &'v str, name: &str) -> Option<&'v str> {
    (verbose.lines()).find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

/// The digest of the libraries of the compiler in `sysroot`. A sysroot can be `/usr`, so other libraries there stay out.
pub(crate) async fn compiler_libraries(cx: &mut Cx<'_>, sysroot: &Path) -> Result<Option<B3>, Failure> {
    let dir = sysroot.join(if cfg!(windows) { "bin" } else { "lib" });
    let of_compiler = |name: &str| {
        ["rustc_driver", "LLVM", "std-"]
            .iter()
            .any(|library| name.contains(library))
    };
    files(cx, dir, of_compiler).await
}

/// The digest of each file and directory of `dir` whose name `takes` accepts, by name and content. `None` with none.
async fn files(cx: &mut Cx<'_>, dir: PathBuf, takes: impl Fn(&str) -> bool) -> Result<Option<B3>, Failure> {
    let entries = cx.get::<DirEntries>(&dir).await?;
    let taken = || (entries.iter().flatten()).filter(|entry| takes(&entry.name.to_string_lossy()));
    cx.digest_ahead(taken().map(|entry| dir.join(entry.name))).await;
    let (mut e, mut found) = (Encoder::new(Domain::Fingerprint), false);
    for entry in taken() {
        let path = dir.join(entry.name);
        let digest = match followed(cx, &dir, entry).await? {
            EntryKind::Dir => *cx.get::<Tree>(&(path, true)).await?,
            _ => *cx.get::<Digest>(&path).await?,
        };
        if let Some(digest) = digest {
            e.bytes(&native::bytes(entry.name));
            e.digest(&digest);
            found = true;
        }
    }
    Ok(found.then(|| e.finish()))
}

/// Whether Cargo uses development line tables and accepts nightly configuration for this import.
#[derive(Debug)]
pub(crate) struct CargoDefaults;

impl Query for CargoDefaults {
    const NAME: &'static str = "CargoDefaults";
    type Key = (crate::project::Root, Option<String>, Option<PathBuf>);
    type Value = (bool, bool);

    async fn compute(cx: &mut Cx<'_>, (root, channel, rustup): &Self::Key) -> Result<Self::Value, Failure> {
        // Cargo changed its default during the 1.102 nightly cycle (rust-lang/cargo#17518).
        let defaults = |release: &Version, date: &str, since: &str| {
            let pre = release.pre.as_str();
            let line_tables = match (release.major, release.minor).cmp(&(1, 102)) {
                std::cmp::Ordering::Equal => !pre.starts_with("nightly") || date >= since,
                order => order.is_gt(),
            };
            (line_tables, pre.starts_with("nightly") || pre.starts_with("dev"))
        };
        // A source toolchain file can name an arbitrary local path. Read its distribution manifest as data.
        let selection = Selection {
            channel: channel.clone(),
            ..Selection::default()
        };
        let local = discover::local(cx, &selection).await?;
        if local.is_none()
            && let Some(sysroot) = rustup
            && let Some(bytes) = cx.take(&sysroot.join("lib/rustlib").join(MANIFEST)).await?
            && let Some((release, date)) = channel::cargo_release(&bytes)
        {
            return Ok(defaults(&release, &date, "2026-11-14"));
        }
        let pin = match &local {
            Some(_) => None,
            None => crate::resolve::pinned(cx, root, crate::LOCK, channel.as_deref()).await?,
        };
        let selection = Selection { pin, ..selection };
        let local = match local {
            None if selection.pin.is_some() => discover::local(cx, &selection).await?,
            local => local,
        };
        if let Some(local) = local {
            let cargo = local
                .sysroot
                .join("bin")
                .join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
            let (program, since) = if cx.get::<PathKind>(&cargo).await?.is_some() {
                (cargo, "2026-11-14")
            } else {
                (local.rustc, "2026-11-17")
            };
            let verbose = cx.get::<Probe>(&(program.clone(), vec!["-vV".into()])).await?;
            let field = |name: &str| verbose.lines().find_map(|line| line.strip_prefix(name));
            let release = field("release: ")
                .and_then(|text| Version::parse(text).ok())
                .ok_or_else(|| {
                    vec![Diagnostic::error(
                        "SR2002",
                        format!("cannot probe `{} -vV`: it names no release", program.display()),
                    )]
                })?;
            return Ok(defaults(&release, field("commit-date: ").unwrap_or(""), since));
        }
        if let Some(pin) = selection.pin {
            return Ok(defaults(&pin.release, &pin.date, "2026-11-18"));
        }
        let name = channel.as_deref().unwrap_or("stable");
        Ok(match name.strip_prefix("nightly-") {
            Some(date) => (lock::is_date(date) && date >= "2026-11-18", lock::is_date(date)),
            None if name == "nightly" => (false, true),
            None => Version::parse(name)
                .or_else(|_| Version::parse(&format!("{name}.0")))
                .map_or((false, false), |release| defaults(&release, "", "")),
        })
    }
}

/// Share only a locked distribution's version and built-in host facts. A compiler that changes in place
/// cannot take the signed answers of its predecessor, even when the channel and wrapper stay the same.
async fn compiler_answer(
    cx: &mut Cx<'_>,
    selection: &Selection,
    program: &Path,
    args: Vec<std::ffi::OsString>,
) -> Result<String, Failure> {
    let query = (program.to_path_buf(), args);
    let local = async |cx: &mut Cx<'_>| cx.get::<Probe>(&query).await.map(|s| (*s).clone());
    let (Some(pin), Some(root), Some(store)) = (
        &selection.pin,
        program.parent().and_then(Path::parent),
        cx.store().map(|s| Store::new(s.to_path_buf())),
    ) else {
        return local(cx).await;
    };
    let Some((remote, false)) = crate::exec::team::connection(cx).await? else {
        return local(cx).await;
    };
    let manifest = root.join("lib/rustlib").join(MANIFEST);
    let (Some(host), Some(dist), Some(binary)) = (
        host(),
        *cx.get::<Digest>(&manifest).await?,
        *cx.get::<Digest>(&query.0).await?,
    ) else {
        return local(cx).await;
    };
    if remote.stage.is_none()
        && let Ok(meta) = crate::sys::fs::metadata(program)
        && let Some(answer) =
            crate::sys::fs::probed(&store.path(crate::sys::fs::PROBE_NOTES), program, &query.1, meta.tuple)
    {
        return Ok(answer);
    }
    let Some(libs) = compiler_libraries(cx, root).await? else {
        return local(cx).await;
    };
    let mut key = Encoder::new(Domain::Fingerprint);
    key.str("subrosa team compiler v3");
    key.u64(crate::format::trace::OBSERVATION);
    key.str(&remote.verifier().to_string());
    key.str(&host);
    key.bytes(pin.manifest.as_bytes());
    key.digest(&dist);
    key.digest(&binary);
    key.digest(&libs);
    key.seq(&query.1, |e, arg| e.bytes(&native::bytes(arg)));
    let key = key.finish();
    let failed = |e: std::io::Error| vec![Diagnostic::error("SR5080", e.to_string())];
    if remote.stage.is_none()
        && let Some(answer) = remote.compiler(cx.runtime(), &store, &key).await.map_err(failed)?
    {
        return Ok(answer);
    }
    let value = local(cx).await?;
    if let Some(dir) = &remote.stage
        && (query.1.len() != 1
            || field(&value, "commit-hash") == Some(&pin.commit) && field(&value, "host") == Some(&host))
    {
        remote.stage_compiler(dir, key, value.clone()).map_err(failed)?;
    }
    Ok(value)
}

/// The toolchain of a selection.
#[derive(Debug)]
pub struct Find;

impl Query for Find {
    const NAME: &'static str = "Toolchain";
    type Key = Selection;
    type Value = Toolchain;

    async fn compute(cx: &mut Cx<'_>, selection: &Selection) -> Result<Toolchain, Failure> {
        // The install of the operation leaves each component, the view, and the probes in the store at its end.
        if let Some(mut ended) = cx.lent::<Installing>().and_then(|installing| installing.0.take()) {
            ended.next().await;
        }
        let (located, installed) = match install::toolchain(cx, selection).await? {
            Some(installed) => installed,
            None => match discover::local_or_rustup(cx, selection).await? {
                Some(located) => (located, Vec::new()),
                None => {
                    let channel = selection.channel.as_deref().unwrap_or("stable");
                    let error = Diagnostic::error("SR2001", format!("no toolchain for `{channel}`"))
                        .note("`subrosa.lock` records no build toolchain, and no machine key names a local toolchain")
                        .help(format!(
                            "set the machine key `dist`, or name a sysroot with the machine key `toolchains.{channel}`"
                        ));
                    return Err(vec![error]);
                }
            },
        };
        let verbose = compiler_answer(cx, selection, &located.rustc, vec!["-vV".into()]).await?;
        let rustlib = located.sysroot.join("lib").join("rustlib");
        let components = match located.components {
            true => cx.take(&rustlib.join("components")).await?,
            false => None,
        };
        let unreadable = |reason: &str| {
            vec![Diagnostic::error(
                "SR2002",
                format!("cannot probe `{} -vV`: {reason}", located.rustc.display()),
            )]
        };
        let release = field(&verbose, "release").and_then(|release| Version::parse(release).ok());
        let release = release.ok_or_else(|| unreadable("it names no release"))?;
        let host = field(&verbose, "host").ok_or_else(|| unreadable("it names no host"))?;
        let host = host.to_owned();
        let compiler = |component: &&Component| component.whole || component.name == "rustc";
        let basis = match installed.iter().find(compiler) {
            Some(rustc) => Basis::Installed(rustc.archives.gzip.hash),
            None => {
                let binary = *cx.get::<Digest>(&located.rustc).await?;
                let mut binary = binary.ok_or_else(|| unreadable("the binary does not exist"))?;
                let manifest = match located.manifest {
                    true => *cx.get::<Digest>(&rustlib.join(MANIFEST)).await?,
                    false => None,
                };
                // `x.py build` writes the files of a sysroot again in place, and can keep `rustc`.
                if manifest.is_none() {
                    let libraries = compiler_libraries(cx, &located.sysroot).await?;
                    let tools = *cx.get::<Tree>(&(rustlib.join(&host), true)).await?;
                    let mut e = Encoder::new(Domain::Fingerprint);
                    e.seq(&[Some(binary), libraries, tools], |e, digest| {
                        e.option(digest.as_ref(), |e, digest| e.digest(digest))
                    });
                    binary = e.finish();
                }
                let rustc = match manifest {
                    Some(_) => facts::released(cx, &located.sysroot, ("rustc", &host)).await?,
                    None => None,
                };
                let archive = rustc.map(|rustc| rustc.archives.gzip.hash);
                Basis::Local {
                    binary,
                    manifest,
                    archive,
                }
            }
        };
        let plain = Version::new(release.major, release.minor, release.patch);
        if let (Some(custom), Origin::Installed(name)) = (&selection.custom, &located.origin)
            && custom.release != plain
        {
            let message = format!(
                "the archive of `{name}` for `{host}` holds rustc {release}, not rustc {}",
                custom.release
            );
            let help =
                format!("set `release = \"{plain}\"` in `[toolchains.{name}]`, or name an archive of the release");
            return Err(vec![Diagnostic::error("SR2004", message).help(help)]);
        }
        let identity = Identity { verbose, basis };
        // rustc writes `unknown` when it was built without a commit.
        let date = identity.field("commit-date").filter(|&date| date != "unknown");
        let components = components.map_or_else(String::new, |bytes| String::from_utf8_lossy(&bytes).into_owned());
        let gcc_ld = rustlib.join(&host).join("bin").join("gcc-ld");
        let listed = cx.get::<DirEntries>(&gcc_ld).await?;
        let wrappers: Vec<&str> = (listed.as_ref().as_ref()).map_or_else(Vec::new, |entries| {
            entries.into_iter().filter_map(|entry| entry.name.to_str()).collect()
        });
        let found = (components.as_str(), wrappers.as_slice());
        let capabilities = Capabilities::of(&release, date, &host, found);
        // The channel manifest of the lock names an installed toolchain, and one of rustup with the same compiler.
        let named = |pin: &&lock::Toolchain| match &identity.basis {
            Basis::Installed(_) => true,
            Basis::Local { manifest, .. } => {
                manifest.is_some() && pin.release == release && identity.field("commit-hash") == Some(&*pin.commit)
            }
        };
        let manifest = selection.pin.as_ref().filter(named).map(|pin| pin.manifest);
        Ok(Toolchain {
            origin: located.origin,
            rustc: located.rustc,
            sysroot: located.sysroot,
            identity,
            release,
            host,
            capabilities,
            manifest,
            installed,
        })
    }
}

persist!(Selection {
    channel,
    pin,
    custom,
    std,
    components,
    rustup
});

persist!(Custom { release, archives });

impl Persist for Origin {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        let (tag, name) = match self {
            Self::Local(name) => (0, name),
            Self::Installed(name) => (1, name),
        };
        e.tag(tag);
        name.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Local(String::decode(d)?)),
            1 => Some(Self::Installed(String::decode(d)?)),
            _ => None,
        }
    }
}

impl Persist for Toolchain {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.origin.encode(e);
        self.rustc.encode(e);
        self.sysroot.encode(e);
        self.identity.verbose.encode(e);
        match &self.identity.basis {
            Basis::Installed(archive) => {
                e.tag(0);
                archive.encode(e);
            }
            Basis::Local {
                binary,
                manifest,
                archive,
            } => {
                e.tag(1);
                binary.encode(e);
                manifest.encode(e);
                archive.encode(e);
            }
        }
        self.release.encode(e);
        self.host.encode(e);
        self.capabilities.encode(e);
        self.installed.encode(e);
        self.manifest.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            origin: Origin::decode(d)?,
            rustc: PathBuf::decode(d)?,
            sysroot: PathBuf::decode(d)?,
            identity: Identity {
                verbose: String::decode(d)?,
                basis: match d.u8()? {
                    0 => Basis::Installed(Sha256::decode(d)?),
                    1 => Basis::Local {
                        binary: B3::decode(d)?,
                        manifest: Persist::decode(d)?,
                        archive: Persist::decode(d)?,
                    },
                    _ => return None,
                },
            },
            release: Version::decode(d)?,
            host: String::decode(d)?,
            capabilities: Capabilities::decode(d)?,
            installed: Persist::decode(d)?,
            manifest: Persist::decode(d)?,
        })
    }
}

#[cfg(test)]
mod tests;
