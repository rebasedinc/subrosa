//! Target facts: the cfg of one target, as `rustc --print cfg` gives it.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use super::{
    Component, Find, Origin, Selection,
    install::{lacks, published},
};
use crate::{
    diagnostic::Diagnostic,
    digest::Sink,
    engine::{
        Cx, Failure, Query,
        inputs::{DirEntries, Probe},
    },
    format::{
        cfg::{Class, Condition, class},
        state::{Decoder, Persist, Writer, persist},
    },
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
    /// The `rust-std` of the target, for a toolchain that subrosa installs, which each unit of the target keys.
    pub library: Option<Component>,
    /// The sanitizer of the probe, which each unit of the target role takes. `None` for the host role.
    pub sanitizer: Option<Sanitizer>,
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
        let toolchain = cx.get::<Find>(selection).await?;
        let rustc = toolchain.rustc.clone();
        let mut args = arguments(target);
        args.extend(sanitizer.map(|sanitizer| format!("-Zsanitizer={}", sanitizer.as_str()).into()));
        let output = match (cx.get::<Probe>(&(rustc.clone(), args.clone())).await, sanitizer) {
            (Err(errors), Some(sanitizer)) => return Err(refused(*sanitizer, target, &errors)),
            (output, _) => output?,
        };
        let mut facts = Facts::parse(target, &output).ok_or_else(|| {
            let message = format!(
                "cannot probe `{} {}`: invalid target facts or missing crate name",
                rustc.display(),
                args.join(OsStr::new(" ")).display()
            );
            vec![Diagnostic::error("SR2002", message)]
        })?;
        if let (Some(pin), Origin::Installed(name)) = (&selection.pin, &toolchain.origin) {
            let held = (toolchain.installed.iter())
                .find(|component| component.name == "rust-std" && component.target == *target);
            let library = match held {
                Some(library) => Some(library.clone()),
                None => published(cx, pin, &[("rust-std", target)]).await?.pop().flatten(),
            };
            facts.library = Some(library.ok_or_else(|| vec![lacks(name, "rust-std", target)])?);
        }
        facts.sanitizer = *sanitizer;
        Ok(facts)
    }
}

/// SR2008 for each error of the failed probe of `sanitizer` on `target`: each note gives the line of rustc.
fn refused(sanitizer: Sanitizer, target: &str, errors: &[Diagnostic]) -> Failure {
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
        let toolchain = cx.get::<Find>(selection).await?;
        let (rustc, installed) = (toolchain.rustc.clone(), !toolchain.installed.is_empty());
        let args = [
            "-",
            "--crate-name",
            "___",
            "--crate-type",
            kind.as_str(),
            "--print",
            "file-names",
            "--print",
            "target-libdir",
            "--target",
            target,
        ];
        let output = cx.get::<Probe>(&(rustc, args.map(OsString::from).to_vec())).await?;
        let invalid = || {
            vec![Diagnostic::error(
                "SR2002",
                "rustc prints an invalid artifact file name",
            )]
        };
        let mut lines = output.lines();
        let (file, dir) = match (lines.next(), lines.next()) {
            (Some(file), Some(dir)) => (file, PathBuf::from(dir)),
            (Some(dir), None) if Path::new(dir).is_absolute() => {
                let message = format!("target `{target}` does not support `{}` artifacts", kind.as_str());
                return Err(vec![Diagnostic::error("SR2003", message)]);
            }
            _ => return Err(invalid()),
        };
        let (prefix, extension) = file.split_once("___").ok_or_else(invalid)?;
        if lines.next().is_some() || !dir.is_absolute() || file.contains(['/', '\\']) {
            return Err(invalid());
        }
        // Installed-toolchain target facts retain their standard library. No single component-set view holds
        // libraries for every target.
        if installed {
            cx.check::<Target>(&(selection.clone(), target.clone(), None)).await?;
            return Ok((prefix.to_owned(), extension.to_owned()));
        }
        let listed = cx.get::<DirEntries>(&dir).await?;
        // A bare-metal target has `core` and no `std`.
        let has_core = listed.as_ref().as_ref().is_some_and(|entries| {
            entries.into_iter().any(|entry| {
                let name = entry.name.as_encoded_bytes();
                name.starts_with(b"libcore-") && name.ends_with(b".rlib")
            })
        });
        if !has_core {
            let message = format!("the selected toolchain lacks `target:{target}`");
            return Err(vec![Diagnostic::error("SR2003", message).help(format!(
                "install the standard library for `{target}` in this toolchain"
            ))]);
        }
        Ok((prefix.to_owned(), extension.to_owned()))
    }
}

persist!(Facts {
    target,
    cfg,
    layouts,
    library,
    sanitizer
});

#[cfg(test)]
mod tests;
