//! The build of the fact collector of a toolchain (`evidence::collected`). The first reader of facts asks for it. A check
//! loads the collector that the store holds ([`Toolchain::collector`]), and builds none.

use std::{
    borrow::Cow,
    ffi::OsString,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use super::{Component, MANIFEST, Toolchain, component, install};
use crate::{
    diagnostic::Diagnostic,
    evidence::collected,
    format::{semver::Version, toml},
    source::{Location, archive},
    store::Store,
    sys::{
        net::client::Net,
        process::{self, ProcessSpec, Status},
        rt,
    },
};

/// The longest compile of [`compiled`].
pub(crate) const DEADLINE: Duration = Duration::from_secs(300);

/// The record of a collector that did not build, beside the path of its library. No later request builds it again.
const FAILED: &str = "failed";

/// Whether the collector compiles with a rustc of `release`: 1.100 or later.
pub(crate) fn supports(release: &Version) -> bool {
    (release.major, release.minor) >= (1, 100)
}

/// Gives the store the collector of `toolchain`, which its `rustc` builds with the variables `host`. An installed
/// `rustc-dev` gives the crates of the compiler. For another toolchain, `dist` gives that component, as the channel
/// manifest in the sysroot names it, and its files go after the build. One process does this work at a time, and `shown`
/// takes its start and its end.
///
/// # Errors
///
/// SR2001 when nothing gives `rustc-dev`, SR5002 for a store that fails, SR8302 for a collector that does not build, and
/// each error of the download.
pub(crate) async fn fetch(
    runtime: &rt::Context,
    (net, store, dist): (&Net, &Store, Option<&Location>),
    (toolchain, host): (&Toolchain, &[(OsString, OsString)]),
    shown: impl AsyncFn(bool),
) -> Result<(), Diagnostic> {
    let library = store.toolchains(&collected::file(&collected::key(&toolchain.identity.digest())));
    store.hold(&library);
    let at = library.clone();
    let begin = move || {
        std::fs::create_dir_all(at.parent().unwrap_or(&at))?;
        Ok(ended(&at))
    };
    let known = runtime.blocking(0, begin).await;
    if !known.map_err(|error: io::Error| install::stored(&error))? {
        shown(true).await;
        let built = build(runtime, (net, store, dist), (toolchain, host), &library).await;
        shown(false).await;
        built?;
    }
    let read = move || match library.exists() {
        true => Ok(()),
        false => Err(unbuilt(&library.with_file_name(FAILED))),
    };
    runtime.blocking(0, read).await
}

/// Whether the build of the collector at `library` ended, also with a failure.
fn ended(library: &Path) -> bool {
    library.exists() || library.with_file_name(FAILED).exists()
}

/// SR8302 with the first error of rustc in `record`.
fn unbuilt(record: &Path) -> Diagnostic {
    let Ok(text) = std::fs::read(record) else {
        return Diagnostic::error("SR8302", "the build of the fact collector did not end");
    };
    let text = String::from_utf8_lossy(&text);
    let first = (text.lines().find(|line| line.starts_with("error"))).or_else(|| text.lines().next());
    let message = format!(
        "the fact collector did not build for this toolchain: {}",
        first.unwrap_or_default()
    );
    let help = format!("read `{0}`. Remove `{0}` to build it again", record.display());
    Diagnostic::error("SR8302", message).help(help)
}

/// The build of [`fetch`], unless a peer ended it.
async fn build(
    runtime: &rt::Context,
    (net, store, dist): (&Net, &Store, Option<&Location>),
    (toolchain, host): (&Toolchain, &[(OsString, OsString)]),
    library: &Path,
) -> Result<(), Diagnostic> {
    let locked = archive::exclusive(runtime, library, ended).await;
    let Some(lock) = locked.map_err(|error| install::stored(&error))? else {
        return Ok(());
    };
    let mut search = vec![toolchain.sysroot.join("lib")];
    let mut unpacked = None;
    if !(toolchain.capabilities.each()).any(|(name, has)| has && name == "rustc-dev") {
        let component = named(runtime, toolchain).await?;
        let place = (net, store, dist.ok_or_else(install::no_dist)?);
        let fetched = install::unpacked(runtime, place, &component).await;
        let (files, root) = fetched.map_err(|mut error| {
            // The help of a download names commands that do not fetch this component.
            error.help.clear();
            error.help("compiler facts need this component one time for each toolchain. The next request tries again")
        })?;
        search.push(root.join("lib/rustlib").join(&toolchain.host).join("lib"));
        unpacked = Some(files);
    }
    let mut args: Vec<OsString> = [
        "--edition=2024",
        "--crate-name=sr_facts",
        "--crate-type=dylib",
        "-Cprefer-dynamic",
        "-Copt-level=2",
        "-o",
        "sr_facts.tmp",
    ]
    .map(Into::into)
    .into();
    args.extend(search.into_iter().flat_map(|dir| ["-L".into(), dir.into()]));
    let at = library.to_path_buf();
    let publish = move |private: &Path| std::fs::rename(private.join("sr_facts.tmp"), at);
    let sources = collected::sources().map(|(path, text)| (path, text.into()));
    compiled(
        runtime,
        (&toolchain.rustc, host.to_vec()),
        (library.with_file_name("build"), sources.collect(), args),
        (library.with_file_name(FAILED), publish),
    )
    .await;
    if let Some(files) = unpacked {
        runtime.release(files).await;
    }
    drop(lock);
    Ok(())
}

/// The component `rustc-dev` of `toolchain`, from the channel manifest in its sysroot.
///
/// # Errors
///
/// SR2001 for a sysroot that names no such component, as that of a system package.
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

/// The files of a crate: the path of each one from the directory of the crate, and its text.
type Sources = Vec<(&'static str, Cow<'static, str>)>;

/// Compiles the crate of the files `sources`, whose root is `source.rs`, with `rustc`, the variables `vars` and the
/// arguments `args`, in a new directory beside `dir`: rustc names its intermediate objects by the crate alone. `publish`
/// takes that directory after a compile that passed. One that failed leaves `record`: how it stopped, and the start of the
/// errors of rustc. One that did not start or end leaves neither, so a later request tries again.
pub(crate) async fn compiled(
    runtime: &rt::Context,
    (rustc, mut vars): (&Path, Vec<(OsString, OsString)>),
    (dir, sources, mut args): (PathBuf, Sources, Vec<OsString>),
    (record, publish): (PathBuf, impl FnOnce(&Path) -> io::Result<()> + Send + 'static),
) {
    let private = crate::sys::fs::unique(&dir);
    let at = private.clone();
    let bytes = sources.iter().map(|(_, text)| text.len()).sum();
    let begin = move || {
        (sources.iter()).try_for_each(|(path, text)| {
            let path = at.join(path);
            std::fs::create_dir_all(path.parent().unwrap_or(&at))?;
            std::fs::write(path, &**text)
        })
    };
    let begun = runtime.blocking(bytes, begin).await;
    args.push("source.rs".into());
    // A stable compiler takes the crates of the compiler, and the option of the collector, only with this variable.
    vars.push(("RUSTC_BOOTSTRAP".into(), "1".into()));
    let spec = ProcessSpec {
        stdout: false,
        deadline: Some(DEADLINE),
        ..ProcessSpec::new(rustc.to_path_buf(), args, vars, private.clone())
    };
    let ran = match begun.and(runtime.tokens().acquire().await) {
        Ok(token) => process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await,
        Err(error) => Err(error),
    };
    let end = move || {
        match ran {
            // A reader finds nothing after a failed publication, and a later request tries again.
            Ok(result) if result.status == Status::Exited(0) => drop(publish(&private)),
            Ok(result) => {
                let mut text = format!("rustc stopped: {}\n", result.status.ended(Some(DEADLINE))).into_bytes();
                // An unreadable capture leaves only the first line, and a lost record costs one more compile.
                drop((result.stderr.reader()).and_then(|errors| errors.take(64 << 10).read_to_end(&mut text)));
                drop(std::fs::write(record, text));
            }
            Err(_) => {}
        }
        // A directory that stays costs its objects until a sweep removes the directory above it.
        drop(std::fs::remove_dir_all(&private));
    };
    runtime.blocking(0, end).await;
}
