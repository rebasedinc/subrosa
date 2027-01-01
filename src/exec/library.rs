//! The standard library of a target for which a toolchain has none. Each compiler comes with the sources of its `core`
//! and `alloc`, the component `rust-src`. One build of them gives the archives that Rust publishes for each other
//! target with no `std`, and each build for the target then takes them as it takes a `rust-std`.

use std::{
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use super::{Built, Report};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        Cx, Failure, Query,
        inputs::{Digest, Drift, FileDigest, Written},
    },
    format::toml::string_array,
    plan::{Listed, Request},
    project::{CrateKind, Root, TargetFlags, config::Settings, import},
    resolve::UpdateEdits,
    source::Origins,
    store::Store,
    sys::{fs::Edit, rt},
    toolchain::{self, Component, Facts, Library, Mode, Toolchain, lower},
};

/// The native manifest of the workspace, with the settings of the profile `dist` of `library/Cargo.toml`, with which
/// Rust makes its own archives. Bitcode lets a program with LTO take the library, and one object for each intrinsic
/// keeps the others out of a program. The variable lets the compiler of a stable release take the features of its
/// library.
const SETTINGS: &str = r#"[workspace]
members = ["alloc"]

[env]
RUSTC_BOOTSTRAP = "1"

[profile.library.packages.compiler_builtins]
codegen-units = 10000

[profile.library]
inherits = "release"
codegen-units = 1
rustflags = ["-Cembed-bitcode=yes"]
"#;

/// The last mapping gives the files of this build their names in Rust diagnostics.
pub(super) const REMAP: &str = "--remap-path-prefix==";

/// The same source name serves diagnostics and debug information from an installed or source-built library.
pub(super) fn prefix(toolchain: &Toolchain) -> String {
    let commit = toolchain.identity.field("commit-hash").unwrap_or("unknown");
    format!("/rustc/{commit}/library")
}

/// The library of the target of `facts` for `compiler`, whose `toolchain` has none, from the sources of that toolchain,
/// with each flag that `entries` give to the target.
///
/// # Errors
///
/// SR2003 for a toolchain with no sources, and for a build of them that fails.
pub(crate) async fn library(
    cx: &mut Cx<'_>,
    (compiler, toolchain): (&lower::Compiler, &Toolchain),
    (facts, entries): (&Facts, &[TargetFlags]),
) -> Result<Library, Failure> {
    let host = &compiler.facts[0].1;
    let sysroot = toolchain::sources(cx, (&compiler.selection, toolchain), (host, &facts.target)).await?;
    let mut flags: Vec<_> = (entries.iter())
        .filter(|entry| facts.holds(&entry.condition, &|_, _| false))
        .flat_map(|entry| entry.rustflags.iter().cloned())
        .collect();
    flags.push(format!("{REMAP}{}", prefix(toolchain)));
    let key = ((sysroot, toolchain.identity.digest()), facts.target.clone(), flags);
    let component = cx.get::<Sourced>(&key).await?;
    Ok(Library {
        digest: B3::of(component.archives.gzip.hash.as_bytes()),
        component: Some((*component).clone()),
    })
}

/// The enclosing build supplies the compiler identity. Only the internal build of its sources receives this grant.
pub(super) struct Source(pub(super) B3);

/// The `rust-std` that a build makes from the sources in a sysroot, with the compiler of an identity, for a target,
/// with more flags for the target. It reads no project, so one library serves each project whose flags are equal.
#[derive(Debug)]
pub(crate) struct Sourced;

impl Query for Sourced {
    const NAME: &'static str = "StandardLibrary";
    type Key = ((PathBuf, B3), String, Vec<String>);
    type Value = Component;

    async fn compute(cx: &mut Cx<'_>, ((sysroot, identity), target, flags): &Self::Key) -> Result<Component, Failure> {
        let runtime = cx.runtime();
        let dir = sysroot.join(toolchain::library_dir());
        let store = Store::new(cx.store().map(Path::to_path_buf).ok_or_else(|| {
            let message =
                format!("subrosa builds the library of `{target}` into the store, and the key `store` names none");
            vec![Diagnostic::error("SR5001", message)]
        })?);
        // The library has its own plan and lock. Its transfers count toward the cost of this command.
        let mut engine = cx.apart();
        // Only the final flag comes from this module. Check the target flags before adding the bootstrap options.
        if let Some((remap, target_flags)) = flags.split_last()
            && remap.starts_with(REMAP)
            && crate::project::rustflags::portable(target_flags.iter().map(String::as_str))
        {
            engine.lend(Source(*identity));
        }
        if let Some(settings) = cx.lent::<Settings>() {
            engine.lend(settings.clone());
        }
        if let Some(origins) = cx.lent::<Origins>() {
            engine.lend(origins.clone());
        }
        let jobs = runtime.tokens().count();
        engine.lend(match cx.lent::<Report>() {
            Some(report) => Report {
                jobs: report.jobs,
                operation: report.operation.clone(),
                budget: report.budget,
                room: report.room.clone(),
                ..Report::default()
            },
            None => Report {
                jobs,
                ..Report::default()
            },
        });
        engine.lend(UpdateEdits::default());
        // The native files of the sources stay in memory, so nothing writes into a sysroot. Their directory is a name.
        let root = Root {
            dir: Arc::from(&*dir),
            workspace: true,
            trial: Some(Arc::from(store.toolchains("library"))),
            deps: false,
        };
        // `alloc` needs only `core` and `compiler_builtins`, which are beside it, so it is the one member.
        let member = Path::new("alloc");
        let lowering = engine.get::<import::TrialLowering>(runtime, &dir.join(member)).await?;
        let lowered = (lowering.files.iter())
            .find(|(path, _)| path == crate::MANIFEST)
            .map_or("", |(_, text)| text);
        // The C sources of compiler-rt, which no build here takes, need a package of a registry.
        let package: String = (lowered.split_inclusive('\n'))
            .skip_while(|line| *line != "[package]\n")
            .filter(|line| !line.starts_with("compiler-builtins-c "))
            .collect();
        // BPF needs full types for the kernel. Parallel LLVM workers assign different IDs to the same BPF intrinsics.
        let (debug, jobs): (_, &[&str]) = if target.starts_with("bpf") {
            ("full", &["-Zunstable-options", "--jobs-backend=1"])
        } else {
            ("limited", &[])
        };
        // rustc takes a crate of this library from the sysroot alone, so a program can have its own `core`.
        let flags = std::iter::once("-Zforce-unstable-if-unmarked")
            .chain(jobs.iter().copied())
            .chain(flags.iter().map(String::as_str));
        let flags = string_array(flags);
        let settings = format!("{SETTINGS}debug = \"{debug}\"\n\n[target.{target}]\nrustflags = {flags}\n");
        let edits = [(Path::new(""), settings), (member, package)].map(|(at, text)| Edit {
            path: root.native().join(at).join(crate::MANIFEST),
            base: None,
            bytes: Some(text.into_bytes()),
        });
        engine.propose(runtime, &edits)?;
        // The rule of the bootstrap of Rust: a target with no C library takes `memcpy` and its like from the library.
        let bare = ["-none", "nvptx", "switch"].iter().any(|part| target.contains(part));
        let request = Request {
            packages: vec!["alloc".to_owned()],
            kinds: vec![CrateKind::Lib],
            target: Some(target.clone()),
            profile: "library".to_owned(),
            features: Listed::new(bare.then(|| "compiler-builtins-mem".to_owned()).into_iter().collect()),
            ..Request::default()
        };
        let key = (root, request, (Mode::Build, store.root().to_path_buf()));
        // The progress of the command names a build that takes more than a moment.
        let mut slow = false;
        let built = {
            let mut build = pin!(engine.get::<Built>(runtime, &key));
            match rt::until(rt::sleep(Duration::from_secs(1)), build.as_mut()).await {
                Ok(built) => built,
                Err(()) => {
                    slow = true;
                    cx.counts().installing.fetch_add(1, Ordering::Relaxed);
                    build.await
                }
            }
        };
        let report = engine.reclaim::<Report>().unwrap_or_default();
        // Planning can build the library before the session installs the main report.
        let outer = if let Some(outer) = cx.lent::<Report>() {
            Some(outer)
        } else {
            cx.lent::<crate::plan::Ahead>()
                .and_then(|ahead| ahead.0.as_mut())
                .map(|(_, report)| report)
        };
        if let Some(outer) = outer {
            outer.remote += report.remote;
            if outer.remote_error.is_none() {
                outer.remote_error = report.remote_error;
            }
        }
        let outcome = built.map_err(|errors| {
            let message = format!("the build of the standard library of `{target}` from `rust-src` failed");
            let mut error = Diagnostic::error("SR2003", message);
            for given in &report.rendered {
                error = error.note(given.reported.rendered());
            }
            std::iter::once(error).chain(errors).collect::<Failure>()
        })?;
        let archives = (outcome.done().filter(|done| !done.run))
            .flat_map(|done| {
                done.artifacts
                    .iter()
                    .map(|(name, _)| (name.clone(), store.path(&done.dir).join(name)))
            })
            .filter(|(name, _)| name.ends_with(".rlib") || name.ends_with(".rmeta"))
            .collect();
        let kept = toolchain::keep(runtime, &store, (target, archives)).await;
        let (component, paths) = kept.map_err(|error| vec![error])?;
        if slow {
            cx.counts().installed.fetch_add(1, Ordering::Release);
        }
        // A change of a source, and a sweep of the library, build it again.
        let mut sources = engine.keys::<FileDigest>();
        sources.append(&mut engine.keys::<Digest>());
        sources.retain(|path| path.starts_with(&dir));
        sources.sort_unstable();
        sources.dedup();
        for path in &sources {
            if *cx.get::<Digest>(path).await? != *engine.get::<Digest>(runtime, path).await? {
                cx.get::<Drift>(&dir).await?;
            }
        }
        for path in &paths {
            cx.get::<Written>(path).await?;
        }
        Ok(component)
    }
}
