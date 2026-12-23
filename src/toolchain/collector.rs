//! The fact collector of a toolchain (`evidence::collected`): one build for each key, beside the other drivers of the
//! toolchains in the store. Only its build needs `rustc-dev`. A compile that loads it holds the library of rustc.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(feature = "editor")]
use super::{Component, MANIFEST, Toolchain, component, install};
#[cfg(feature = "editor")]
use crate::{
    diagnostic::Diagnostic,
    format::toml,
    source::{Location, archive},
    sys::net::client::Net,
};
use crate::{
    digest::B3,
    evidence::collected,
    store::Store,
    sys::{
        process::{self, ProcessSpec, Status},
        rt,
    },
};

/// The longest build of the collector.
const DEADLINE: Duration = Duration::from_secs(300);

/// The collector of `key`, which the `rustc` of `sysroot` builds with the variables `host` when the store lacks it.
/// `None` when it does not build. Each check then collects no facts, and its other outputs stay the same.
pub(crate) async fn library(
    runtime: &rt::Context,
    store: &Store,
    (rustc, sysroot, host): (&Path, &Path, &[(OsString, OsString)]),
    key: &B3,
) -> Option<PathBuf> {
    let (library, known) = place(runtime, store, key).await?;
    match known {
        Some(built) => built.then_some(library),
        None => build(runtime, (rustc, host), &[sysroot.join("lib")], library).await,
    }
}

/// Gives the store the collector of `toolchain`, which its `rustc` builds with the variables `host`. The build reads
/// `rustc-dev` from a private directory. `dist` gives that component, as the channel manifest in the sysroot names it.
/// One process does this work at a time, and `shown` takes its start and its end.
///
/// # Errors
///
/// SR2001 for a toolchain whose sysroot names no `rustc-dev`, SR5002 for a store that fails, SR8302 for a collector
/// that does not build, and each error of the download.
#[cfg(feature = "editor")]
pub(crate) async fn fetch(
    runtime: &rt::Context,
    (net, store, dist): (&Net, &Store, &Location),
    (toolchain, host): (&Toolchain, &[(OsString, OsString)]),
    shown: impl AsyncFn(bool),
) -> Result<(), Diagnostic> {
    let key = collected::key(&toolchain.identity.digest());
    let failed = |error: std::io::Error| install::stored(&error);
    let found = place(runtime, store, &key).await;
    let (library, built) =
        found.ok_or_else(|| failed(std::io::Error::other("it has no directory for the fact collector")))?;
    if built.is_none() {
        let component = named(runtime, toolchain).await?;
        shown(true).await;
        let work = async {
            let made = |library: &Path| known(library).is_some();
            // `None` for a collector that a peer built.
            let Some(lock) = archive::exclusive(runtime, &library, made).await.map_err(failed)? else {
                return Ok(());
            };
            let unpacked = install::unpacked(runtime, (net, store, dist), &component).await;
            let (files, root) = unpacked.map_err(|mut error| {
                // The help of a download names commands that do not fetch this component.
                error.help.clear();
                error.help("compiler facts need this component one time for each toolchain. The next save tries again")
            })?;
            let crates = root.join("lib/rustlib").join(&toolchain.host).join("lib");
            let search = [toolchain.sysroot.join("lib"), crates];
            build(runtime, (&toolchain.rustc, host), &search, library.clone()).await;
            runtime.release(files).await;
            drop(lock);
            Ok(())
        };
        let ended = work.await;
        shown(false).await;
        ended?;
    }
    let read = move || match known(&library) {
        Some(true) => Ok(()),
        _ => Err((collected::unbuilt(&library))
            .unwrap_or_else(|| Diagnostic::error("SR8302", "the build of the fact collector did not end"))),
    };
    runtime.blocking(0, read).await
}

/// The component `rustc-dev` of `toolchain`, from the channel manifest in its sysroot.
///
/// # Errors
///
/// SR2001 for a sysroot that names no such component, as that of a system package.
#[cfg(feature = "editor")]
async fn named(runtime: &rt::Context, toolchain: &Toolchain) -> Result<Component, Diagnostic> {
    let manifest = toolchain.sysroot.join("lib/rustlib").join(MANIFEST);
    let host = toolchain.host.clone();
    let read = move || {
        let bytes = std::fs::read(manifest).ok()?;
        component(&toml::parse(&bytes).ok()?, "rustc-dev", &host).ok()?
    };
    runtime.blocking(1 << 20, read).await.ok_or_else(|| {
        let message = format!(
            "compiler facts need `rustc-dev`, and no dist gives it for the toolchain at `{}`: use a toolchain that rustup \
             or subrosa installs",
            toolchain.sysroot.display()
        );
        Diagnostic::error("SR2001", message)
    })
}

/// The path of the collector of `key` in a directory that exists, and what [`known`] gives for it. `None` for a store
/// that cannot hold the directory.
async fn place(runtime: &rt::Context, store: &Store, key: &B3) -> Option<(PathBuf, Option<bool>)> {
    let library = store.toolchains(&collected::file(key));
    store.hold(library.parent()?);
    runtime
        .blocking(0, move || {
            let dir = library.parent()?;
            std::fs::create_dir_all(dir).ok()?;
            // The loader can resolve a symlink or expand a short Windows path before it reports the image.
            #[cfg(any(target_os = "macos", windows))]
            let library = crate::sys::fs::real(dir).ok()?.join(library.file_name()?);
            let known = known(&library);
            Some((library, known))
        })
        .await
}

/// Whether the collector at `library` built. `None` before its first build.
fn known(library: &Path) -> Option<bool> {
    match library.exists() {
        true => Some(true),
        false => library.with_file_name(collected::FAILED).exists().then_some(false),
    }
}

/// Builds the collector at `library` with `rustc`, the variables `host` and the crates of the directories `search`.
/// `None` when it does not build. The record of the failure stays beside the library, so no later check builds it again.
///
/// Two builds can run at one time, also in one process. Each one builds in a private directory, because rustc writes
/// its intermediate objects beside the output under names that only the crate name sets. One rename publishes it.
async fn build(
    runtime: &rt::Context,
    (rustc, host): (&Path, &[(OsString, OsString)]),
    search: &[PathBuf],
    library: PathBuf,
) -> Option<PathBuf> {
    let dir = library.parent()?.to_path_buf();
    let private = crate::sys::fs::unique(&dir.join("build"));
    let (source, built) = (private.join("sr_facts.rs"), private.join("sr_facts.tmp"));
    let at = source.clone();
    runtime
        .blocking(collected::SOURCE.len(), move || {
            std::fs::create_dir(at.parent()?).ok()?;
            std::fs::write(&at, collected::SOURCE).ok()
        })
        .await?;
    let mut args: Vec<OsString> = [
        "--edition=2024",
        "--crate-name=sr_facts",
        "--crate-type=dylib",
        "-Cprefer-dynamic",
        "-Copt-level=2",
    ]
    .map(Into::into)
    .into();
    args.extend(search.iter().flat_map(|dir| ["-L".into(), dir.into()]));
    args.extend(["-o".into(), built.clone().into(), source.into()]);
    // The collector uses the compiler crates, which a stable compiler gives only with `RUSTC_BOOTSTRAP`.
    let mut env = host.to_vec();
    env.push(("RUSTC_BOOTSTRAP".into(), "1".into()));
    let spec = ProcessSpec {
        stdout: false,
        deadline: Some(DEADLINE),
        ..ProcessSpec::new(rustc.to_path_buf(), args, env, private.clone())
    };
    let ran = match runtime.tokens().acquire().await {
        Ok(token) => process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await,
        Err(error) => Err(error),
    };
    let publish = move || {
        let published = match ran {
            // A peer can publish first. Windows then refuses to replace the library while a compile maps it.
            Ok(result) if result.status == Status::Exited(0) => {
                (std::fs::rename(&built, &library).is_ok() || library.exists()).then_some(library)
            }
            Ok(result) => {
                use std::io::Read;
                let mut record = format!("rustc stopped: {}\n", result.status.ended(Some(DEADLINE))).into_bytes();
                // The record keeps the start of the errors of rustc. An unreadable capture leaves only the first line.
                drop((result.stderr.reader()).and_then(|errors| errors.take(64 << 10).read_to_end(&mut record)));
                // Without the record, the next check builds it again, which costs only time.
                drop(std::fs::write(dir.join(collected::FAILED), record));
                None
            }
            // The process did not start or end, so a later check tries again.
            Err(_) => None,
        };
        // A directory that a kill leaves costs its objects until a sweep removes the key directory.
        drop(std::fs::remove_dir_all(&private));
        published
    };
    runtime.blocking(0, publish).await
}
