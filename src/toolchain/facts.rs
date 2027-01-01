//! Target facts: the cfg of one target, as `rustc --print cfg` gives it.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use super::{Component, Find, Origin, Selection, Toolchain, files, install::published, portable};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder, Hashing, Sink},
    engine::{
        Cx, Failure, Query,
        inputs::{Modified, Probe},
    },
    format::{
        cfg::{Class, Condition, class},
        state::{Decoder, Persist, Writer, persist},
        toml,
    },
    model::hash::FastSet,
    project::CrateKind,
};

/// The cfg facts of one target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// The target name.
    pub target: String,
    /// Each fact: a name, or a name and its value, in the order of rustc.
    pub cfg: Vec<(String, Option<String>)>,
    /// The split debug layouts that rustc supports for this target.
    layouts: Vec<String>,
    /// Its standard library. `None` when the toolchain has none, and for facts that only conditions read (`probed`).
    pub library: Option<Library>,
    /// The sanitizer of the probe, which each unit of the target role takes. `None` for the host role.
    pub sanitizer: Option<Sanitizer>,
}

/// The standard library of one target in one toolchain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Library {
    /// The digest of its archive, or of its files for a sysroot of the user. rustc reads them, and no record of an action
    /// names them, so each key holds it.
    pub digest: B3,
    /// Its `rust-std`, for a toolchain that subrosa installs, and for one of rustup that lacks it.
    pub component: Option<Component>,
}

impl Facts {
    /// The cfg facts, crate name, and supported split debug layouts from one compiler query.
    pub(super) fn parse(target: &str, output: &str) -> Option<Self> {
        let identifier = |name: &str| {
            name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
                && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        };
        let fact = |line: &str| {
            let (name, value) = match line.split_once('=') {
                Some((name, value)) => (name, Some(value.strip_prefix('"')?.strip_suffix('"')?.to_owned())),
                None => (line, None),
            };
            identifier(name).then(|| (name.to_owned(), value))
        };
        let mut lines = output.lines();
        let mut cfg = Vec::new();
        loop {
            let line = lines.next()?;
            if line == "___" {
                break;
            }
            cfg.push(fact(line)?);
        }
        Some(Self {
            target: target.to_owned(),
            cfg,
            layouts: lines.map(str::to_owned).collect(),
            library: None,
            sanitizer: None,
        })
    }

    /// Whether `condition` can hold on this target. A custom cfg is unknown, because only a build context passes it.
    #[must_use]
    pub fn admits(&self, condition: &Condition) -> Option<bool> {
        condition.holds(&self.target, &|name, value| match class(name) {
            Class::Custom => None,
            Class::Platform | Class::Build => Some(self.has(name, value)),
        })
    }

    /// Whether `condition` holds in a build of this target that passes the custom cfg `custom`.
    #[must_use]
    pub fn holds(&self, condition: &Condition, custom: &impl Fn(&str, Option<&str>) -> bool) -> bool {
        let fact = |name: &str, value: Option<&str>| {
            Some(match class(name) {
                Class::Custom => custom(name, value),
                Class::Platform | Class::Build => self.has(name, value),
            })
        };
        condition.holds(&self.target, &fact) == Some(true)
    }

    pub(crate) fn split_debuginfo(&self, layout: Option<&'static str>) -> Option<&'static str> {
        layout.filter(|&layout| self.layouts.iter().any(|known| known == layout))
    }

    pub(crate) fn has(&self, name: &str, value: Option<&str>) -> bool {
        (self.cfg.iter()).any(|(fact, known)| fact == name && known.as_deref() == value)
    }
}

/// A sanitizer of `--sanitize <kind>`: `-Zsanitizer=<kind>` for each unit of the target role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sanitizer {
    /// AddressSanitizer.
    Address,
    /// LeakSanitizer.
    Leak,
}

impl Sanitizer {
    /// Each sanitizer, in the order of its value on the command line.
    pub const ALL: [Self; 2] = [Self::Address, Self::Leak];

    /// Its value on the command line and in `-Zsanitizer=<kind>`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Address => "address",
            Self::Leak => "leak",
        }
    }
}

impl Persist for Sanitizer {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.str(self.as_str());
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let name = d.str()?;
        Self::ALL.into_iter().find(|sanitizer| sanitizer.as_str() == name)
    }
}

/// rustc prints the crate name between the cfg facts and the split debug layouts.
pub(super) fn arguments(target: &str) -> Vec<OsString> {
    [
        "--print",
        "cfg",
        "--target",
        target,
        "--crate-name",
        "___",
        "--print=crate-name",
        "--print=split-debuginfo",
        "-",
    ]
    .map(OsString::from)
    .into()
}

/// The facts of a target, from the toolchain of a selection, keyed by the selection, the target, and the
/// sanitizer of the target role.
#[derive(Debug)]
pub struct Target;

impl Query for Target {
    const NAME: &'static str = "Target";
    type Key = (Selection, String, Option<Sanitizer>);
    type Value = Facts;

    async fn compute(cx: &mut Cx<'_>, (selection, target, sanitizer): &Self::Key) -> Result<Facts, Failure> {
        let library = library(cx, selection, target).await?;
        let facts = probed(cx, selection, target, *sanitizer).await?;
        Ok(Facts { library, ..facts })
    }
}

/// The facts of `target` that rustc prints, with no standard library. A lock reads them for a target that this machine
/// cannot build.
pub(crate) async fn probed(
    cx: &mut Cx<'_>,
    selection: &Selection,
    target: &str,
    sanitizer: Option<Sanitizer>,
) -> Result<Facts, Failure> {
    let compiler = cx.get::<Find>(selection).await?;
    let rustc = compiler.rustc.clone();
    let mut args = arguments(target);
    args.extend(sanitizer.map(|sanitizer| format!("-Zsanitizer={}", sanitizer.as_str()).into()));
    let answer = if compiler.manifest.is_some() && target == compiler.host && sanitizer.is_none() {
        super::compiler_answer(cx, selection, &rustc, args.clone()).await
    } else {
        cx.get::<Probe>(&(rustc.clone(), args.clone()))
            .await
            .map(|s| (*s).clone())
    };
    let output = match (answer, sanitizer) {
        (Err(errors), Some(sanitizer)) => return Err(refused(sanitizer, target, &errors)),
        (output, _) => output?,
    };
    let facts = Facts::parse(target, &output).ok_or_else(|| {
        let message = format!(
            "cannot probe `{} {}`: invalid target facts or missing crate name",
            rustc.display(),
            args.join(OsStr::new(" ")).display()
        );
        vec![Diagnostic::error("SR2002", message)]
    })?;
    Ok(Facts { sanitizer, ..facts })
}

/// The standard library of `target` for a build with the toolchain of `selection`: that of the channel manifest of the
/// lock when it supplies one ([`supplied`]), else that of the sysroot. `None` with neither.
pub(super) async fn library(cx: &mut Cx<'_>, selection: &Selection, target: &str) -> Result<Option<Library>, Failure> {
    let toolchain = cx.get::<Find>(selection).await?;
    let supplied = supplied(cx, &toolchain, target).await?;
    let Some(pin) = selection.pin.as_ref().filter(|_| supplied) else {
        let digest = borrowed(cx, &toolchain.sysroot, target).await?;
        return Ok(digest.map(|digest| Library {
            digest,
            component: None,
        }));
    };
    let held =
        (toolchain.installed.iter()).find(|component| component.name == "rust-std" && component.target == target);
    let component = match held {
        Some(library) => Some(library.clone()),
        None => published(cx, pin, &[("rust-std", target)]).await?.pop().flatten(),
    };
    Ok(component.map(|component| {
        let mut e = archived(&component);
        // The pinned manifest also identifies the companion rust-mingw archive.
        if portable::mingw(target) {
            e.bytes(pin.manifest.as_bytes());
        }
        Library {
            digest: e.finish(),
            component: Some(component),
        }
    }))
}

/// Whether the channel manifest of the lock supplies the standard library of `target` to a build with `toolchain`: a
/// view then holds it. A toolchain of rustup needs that only for a library that it lacks, and takes it from a dist.
pub(super) async fn supplied(cx: &mut Cx<'_>, toolchain: &Toolchain, target: &str) -> Result<bool, Failure> {
    Ok(match toolchain.origin {
        Origin::Installed(_) => true,
        Origin::Local(_) => {
            toolchain.manifest.is_some()
                && crate::resolve::dist(cx).await?.is_some()
                && borrowed(cx, &toolchain.sysroot, target).await?.is_none()
                && listed(cx, &toolchain.sysroot, target).await?
        }
    })
}

/// Whether the channel manifest in `sysroot` lists a standard library of `target`. `false` for a sysroot with no
/// manifest.
pub(super) async fn listed(cx: &mut Cx<'_>, sysroot: &Path, target: &str) -> Result<bool, Failure> {
    Ok(named(cx, sysroot, ("rust-std", target)).await?.is_some())
}

/// The component `name` for `target` in the channel manifest that rustup left in `sysroot`.
pub(super) async fn named(
    cx: &mut Cx<'_>,
    sysroot: &Path,
    (name, target): (&str, &str),
) -> Result<Option<Component>, Failure> {
    let manifest = cx.take(&sysroot.join("lib/rustlib").join(super::MANIFEST)).await?;
    let component = |bytes: &[u8]| super::component(&toml::parse(bytes).ok()?, name, target).ok()?;
    Ok(manifest.as_deref().and_then(|bytes| component(bytes)))
}

/// The component `name` for `target` whose files `sysroot` still holds as rustup installed them, so its archive names them
/// on each machine. rustup writes the list of a component after its files, and a later change of a file has a later time.
pub(super) async fn released(
    cx: &mut Cx<'_>,
    sysroot: &Path,
    (name, target): (&str, &str),
) -> Result<Option<Component>, Failure> {
    let files = installed(cx, sysroot, (name, target)).await?;
    let Some(last) = *cx.get::<Modified>(&list(sysroot, (name, target))).await? else {
        return Ok(None);
    };
    for file in files {
        let time = *cx.get::<Modified>(&sysroot.join(file)).await?;
        if time.is_none_or(|time| time > last) {
            return Ok(None);
        }
    }
    named(cx, sysroot, (name, target)).await
}

/// The digest of the library in the archive of `component`, before what else a target adds to it.
fn archived(component: &Component) -> Encoder<Hashing> {
    let mut e = Encoder::new(Domain::Toolchain);
    e.bytes(component.archives.gzip.hash.as_bytes());
    e
}

/// The digest of the standard library of `target` in `sysroot`, which subrosa did not install. `None` when it has none.
/// The library that rustup installed has the digest of the same library from subrosa.
pub(super) async fn borrowed(cx: &mut Cx<'_>, sysroot: &Path, target: &str) -> Result<Option<B3>, Failure> {
    let place = Path::new("lib/rustlib").join(target).join("lib");
    let dir = sysroot.join(&place);
    let mut others = beside(cx, sysroot, target).await?;
    let library = ("rust-std", target);
    let released = match portable::mingw(target) {
        true => None,
        false => released(cx, sysroot, library).await?,
    };
    let Some(component) = released else {
        // A bare-metal target has `core` and no `std`.
        let core = |name: &str| name.starts_with("libcore-") && name.ends_with(".rlib");
        return match files(cx, dir.clone(), core).await? {
            Some(_) => files(cx, dir, |name| !others.contains(name)).await,
            None => Ok(None),
        };
    };
    for file in installed(cx, sysroot, library).await? {
        let entry = Path::new(&file)
            .strip_prefix(&place)
            .ok()
            .and_then(|file| file.iter().next());
        others.extend(entry.and_then(OsStr::to_str).map(str::to_owned));
    }
    let mut e = archived(&component);
    if let Some(added) = files(cx, dir, |name| !others.contains(name)).await? {
        e.digest(&added);
    }
    Ok(Some(e.finish()))
}

/// The file in `sysroot` in which rustup lists what it installed for the component `name` of `target`.
fn list(sysroot: &Path, (name, target): (&str, &str)) -> PathBuf {
    sysroot.join(format!("lib/rustlib/manifest-{name}-{target}"))
}

/// The path in `sysroot` of each file that rustup installed for the component `name` of `target`.
async fn installed(cx: &mut Cx<'_>, sysroot: &Path, component: (&str, &str)) -> Result<Vec<String>, Failure> {
    let list = cx.take(&list(sysroot, component)).await?;
    let list = String::from_utf8_lossy(list.as_deref().map_or(&[], |bytes| bytes));
    Ok((list.lines())
        .filter_map(|line| line.strip_prefix("file:"))
        .map(str::to_owned)
        .collect())
}

/// The names of the files that rustup puts beside the standard library of `target` in `sysroot` for other components: the
/// LLVM of `rustc` and of `llvm-tools`, and the crates of `rustc-dev`. The identity of the compiler stands for them.
pub(crate) async fn beside(cx: &mut Cx<'_>, sysroot: &Path, target: &str) -> Result<FastSet<String>, Failure> {
    let mut names = FastSet::default();
    for component in ["rustc", "rustc-dev", "llvm-tools-preview"] {
        let files = installed(cx, sysroot, (component, target)).await?;
        let name = |file: &String| file.rsplit(['/', '\\']).next().map(str::to_owned);
        names.extend(files.iter().filter_map(name));
    }
    Ok(names)
}

/// SR2008 for `sanitizer` on `target`. Each note gives the line of rustc in the `errors` of its probe.
pub(crate) fn refused(sanitizer: Sanitizer, target: &str, errors: &[Diagnostic]) -> Failure {
    let message = format!(
        "the toolchain refuses the sanitizer `{}` for `{target}`",
        sanitizer.as_str()
    );
    let refusal = Diagnostic::error("SR2008", message)
        .help("build for a target that the sanitizer supports, or with no `--sanitize`");
    vec![
        errors
            .iter()
            .fold(refusal, |refusal, error| refusal.note(error.message.clone())),
    ]
}

/// The prefix and extension of an artifact file on a target. rustc owns their spelling.
#[derive(Debug)]
pub(crate) struct ArtifactName;

impl Query for ArtifactName {
    const NAME: &'static str = "ArtifactName";
    type Key = (Selection, String, CrateKind);
    type Value = (String, String);

    async fn compute(cx: &mut Cx<'_>, (selection, target, kind): &Self::Key) -> Result<Self::Value, Failure> {
        let rustc = cx.get::<Find>(selection).await?.rustc.clone();
        let args = [
            "-",
            "--crate-name",
            "___",
            "--crate-type",
            kind.as_str(),
            "--print",
            "file-names",
            "--target",
            target,
        ];
        let output = cx.get::<Probe>(&(rustc, args.map(OsString::from).to_vec())).await?;
        // rustc drops a crate type that the target does not support, and names no file.
        if output.is_empty() {
            let message = format!("target `{target}` does not support `{}` artifacts", kind.as_str());
            return Err(vec![Diagnostic::error("SR2003", message)]);
        }
        let file = output.trim_end();
        let name = (file.split_once("___")).filter(|_| !file.contains(['/', '\\', '\n']));
        let (prefix, extension) = name.ok_or_else(|| {
            let message = "rustc prints an invalid artifact file name";
            vec![Diagnostic::error("SR2002", message)]
        })?;
        Ok((prefix.to_owned(), extension.to_owned()))
    }
}

persist!(Library { digest, component });
persist!(Facts {
    target,
    cfg,
    layouts,
    library,
    sanitizer
});

#[cfg(test)]
mod tests;
