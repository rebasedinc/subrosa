//! Identity of a library that stock rustc selects with `-Zcodegen-backend`.

use std::path::{Path, PathBuf};

use super::{Basis, MANIFEST, Toolchain};
use crate::{
    digest::{B3, Domain, Encoder},
    engine::{
        Cx, Failure,
        inputs::{Digest, RealPath},
    },
    format::{state::persist, toml},
    plan::Units,
    project,
};

/// The dynamic backend of one codegen profile. A path selects file bytes. A name also selects a distribution component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Backend {
    pub(crate) library: PathBuf,
    pub(crate) identity: B3,
    pub(crate) file: B3,
    /// The installed library matches the file in the distribution component.
    pub(crate) distribution: bool,
}

persist!(Backend {
    library,
    identity,
    file,
    distribution
});

/// Identifies each selected library once per codegen profile. The default compiler performs no library lookup here.
pub(crate) async fn selected(
    cx: &mut Cx<'_>,
    toolchain: &Toolchain,
    units: &Units,
    root: &Path,
) -> Result<Vec<(u32, Backend)>, Failure> {
    let mut selected = Vec::new();
    for (index, codegen) in (0u32..).zip(&units.codegen) {
        let name = project::backend(codegen.flags(&cx.names().read())).map(str::to_owned);
        if let Some(name) = name.filter(|name| name != "llvm")
            && let Some(backend) = library(cx, toolchain, root, &name).await?
        {
            selected.push((index, backend));
        }
    }
    Ok(selected)
}

/// Resolves a path or the two filenames that stock rustc accepts in its host `codegen-backends` directory.
async fn library(cx: &mut Cx<'_>, tc: &Toolchain, root: &Path, name: &str) -> Result<Option<Backend>, Failure> {
    if name.contains('.') {
        let library = root.join(name);
        let Some(file) = *cx.get::<Digest>(&library).await? else {
            return Ok(None);
        };
        return Ok(cx
            .get::<RealPath>(&library)
            .await?
            .as_ref()
            .as_ref()
            .map(|library| Backend {
                library: library.clone(),
                identity: file,
                file,
                distribution: false,
            }));
    }
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Ok(None);
    }
    let dir = tc.sysroot.join("lib/rustlib").join(&tc.host).join("codegen-backends");
    let prefix = std::env::consts::DLL_PREFIX;
    let suffix = std::env::consts::DLL_SUFFIX;
    let mut found = None;
    for version in [format!("-{}", tc.release), String::new()] {
        let path = dir.join(format!("{prefix}rustc_codegen_{name}{version}{suffix}"));
        if let Some(file) = *cx.get::<Digest>(&path).await? {
            if found.is_some() {
                return Ok(None);
            }
            found = Some((path, file));
        }
    }
    let Some((library, file)) = found else { return Ok(None) };
    let component = format!("rustc-codegen-{name}");
    let preview = format!("{component}-preview");
    let part = tc
        .installed
        .iter()
        .find(|part| part.target == tc.host && (part.name == component || part.name == preview))
        .cloned();
    let part = match part {
        None if matches!(tc.identity.basis, Basis::Local { manifest: Some(_), .. }) => {
            let bytes = cx.take(&tc.sysroot.join("lib/rustlib").join(MANIFEST)).await?;
            bytes.as_deref().and_then(|bytes| {
                super::component(&toml::parse(bytes).ok()?, &component, &tc.host)
                    .ok()
                    .flatten()
            })
        }
        other => other,
    };
    let Some(part) = part else { return Ok(None) };
    let relative = library
        .strip_prefix(&tc.sysroot)
        .ok()
        .and_then(Path::to_str)
        .map(|path| path.replace('\\', "/"));
    let distribution = if let Some(path) = relative.filter(|_| name == "cranelift") {
        super::install::matches_component(cx, &part, &path, file).await?
    } else {
        false
    };
    let real = cx.get::<RealPath>(&library).await?;
    let Some(library) = real.as_ref() else { return Ok(None) };
    let mut identity = Encoder::new(Domain::Toolchain);
    identity.bytes(part.archives.gzip.hash.as_bytes());
    Ok(Some(Backend {
        library: library.clone(),
        file,
        identity: identity.finish(),
        distribution,
    }))
}
