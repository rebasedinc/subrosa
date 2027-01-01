//! Format checks: `rustfmt --check` of each crate root of each member, under the tracer, keyed as an
//! action is, by its invocation and the path sets of what it read. `sr fmt` rewrites each crate root that drifts.

use std::{
    borrow::Borrow,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    HOST, Report,
    action::{observed_digest, observed_paths},
    store_error, trace,
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    engine::{
        Cx, Failure, Query,
        inputs::{Digest, Drift, EnvOs, PathKind},
    },
    format::state::persist,
    project::{self, CrateKind, Root, Selected},
    store::{self, Observed, PathSet, Store},
    sys::{
        fs::slashed,
        process::{self, ProcessResult, ProcessSpec, Status},
        rt,
    },
};

/// The `rustfmt` of the toolchain of the project, and each crate root with its configuration and no drift.
#[derive(Debug)]
pub(crate) struct Configured;

/// The format check of each crate root of the project, with the store at the path of its key.
#[derive(Debug)]
pub(crate) struct Formatted;

/// What the checks of a project gave, and how rustfmt runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formats {
    /// The `rustfmt` of the toolchain.
    pub rustfmt: PathBuf,
    /// Each crate root, in the order of the members and of their crates.
    pub roots: Vec<Format>,
}

/// The format check of one crate root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Format {
    /// The package of its crate.
    pub package: String,
    /// The first crate of the root.
    pub krate: String,
    /// The kind of that crate.
    pub kind: CrateKind,
    /// Its file, relative to the root of the project, with `/`.
    pub path: String,
    /// The edition of its crate.
    pub edition: String,
    /// Its configuration: the nearest one from its directory up to the root, as rustfmt finds it for `cargo fmt`. Else
    /// none, for which its run takes an empty file.
    pub config: Option<PathBuf>,
    /// The blob of the diff that rustfmt printed, when it drifts.
    pub drift: Option<B3>,
    /// Why the formatter gave no answer for the crate root, or for a file that it declares.
    pub errors: Vec<Diagnostic>,
}

impl Format {
    /// Resolve the configuration of this crate from its directory up to the real project root.
    pub(crate) async fn configure(&mut self, cx: &mut impl crate::engine::Reads, real: &Path) -> Result<(), Failure> {
        let dir = Path::new(&self.path).parent().unwrap_or_else(|| Path::new(""));
        let nearest = match project::RUSTFMT.nearest(cx, real, dir).await? {
            Some(dir) => real.join(dir),
            None => real.to_owned(),
        };
        self.config = project::RUSTFMT.at_root(cx, &nearest).await?;
        Ok(())
    }
}

impl Query for Configured {
    const NAME: &'static str = "Configured";
    type Key = Root;
    type Value = Formats;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Formats, Failure> {
        let real = project::real(cx, root).await?;
        let selection = cx.get::<Selected>(root).await?;
        let toolchain = project::toolchain(cx, root).await?;
        let rustfmt = crate::toolchain::rustfmt(cx, &selection, &toolchain).await?;
        let mut roots: Vec<_> = (project::fmt::crate_roots(cx, root).await?.into_iter())
            .map(|(.., format)| format)
            .collect();
        for format in &mut roots {
            format.configure(cx, &real).await?;
        }
        Ok(Formats { rustfmt, roots })
    }
}

impl Query for Formatted {
    const NAME: &'static str = "Formatted";
    type Key = (Root, PathBuf);
    type Value = Formats;

    async fn compute(cx: &mut Cx<'_>, (root, store): &Self::Key) -> Result<Formats, Failure> {
        let real = project::real(cx, root).await?;
        let toolchain = project::toolchain(cx, root).await?;
        let Formats { rustfmt, mut roots } = (*cx.get::<Configured>(root).await?).clone();
        let binary = (*cx.get::<Digest>(&rustfmt).await?).unwrap_or_else(|| B3::of(b""));
        let (held, workspace) = (Store::new(store.clone()), store::workspace(&root.dir));
        let mut misses = Vec::new();
        let identity = toolchain.identity.digest();
        let remote = if toolchain.manifest.is_some() {
            super::team::connection(cx)
                .await?
                .filter(|(_, offline)| !offline)
                .map(|(team, _)| Arc::new(team))
        } else {
            None
        };
        let mut host = Vec::new();
        for name in HOST {
            if let Some(value) = &*cx.get::<EnvOs>(&(*name).to_owned()).await? {
                host.push((OsString::from(name), value.clone()));
            }
        }
        let environment = super::reuse::block(host.iter().map(|(name, value)| (name.as_os_str(), value)));
        for (at, format) in roots.iter_mut().enumerate() {
            let settings = match &format.config {
                Some(config) => (*cx.get::<Digest>(config).await?).unwrap_or_else(|| B3::of(b"")),
                None => B3::of(b""),
            };
            let mut e = Encoder::new(Domain::Invocation);
            e.str("rustfmt --check");
            e.digest(&identity);
            e.digest(&binary);
            e.u64(crate::format::trace::OBSERVATION);
            e.digest(&settings);
            e.digest(&environment);
            e.str(&format.edition);
            e.str(&format.path);
            let invocation = e.finish();
            let (store, wanted) = (held.clone(), invocation);
            let sets = cx.runtime().blocking(0, move || store.sets(&wanted)).await;
            let mut hit = None;
            for set in &sets {
                let now = observed_paths(cx, (&real, root), set).await?;
                let (store, key) = (held.clone(), store::key(&invocation, &now.digest()));
                // A local check keeps its result for its workspace alone.
                let local = store::local(&key, &workspace);
                let found = move || store.format(&key).or_else(|| store.format(&local));
                hit = cx.runtime().blocking(0, found).await;
                if hit.is_some() {
                    break;
                }
            }
            if hit.is_none()
                && let Some(team) = &remote
                && let Some((effects, _, measured)) = team
                    .pass(cx.runtime(), &invocation)
                    .await
                    .map_err(super::team::failed)?
            {
                let inputs = effects.inputs;
                if effects.cases.is_some() || !inputs.env.is_empty() {
                    return Err(super::team::failed(crate::format::team::invalid()));
                }
                if observed_paths(cx, (&real, root), &inputs.path_set()).await? == inputs {
                    super::report(cx, |report| report.remote += measured);
                    continue;
                }
            }
            match hit {
                Some(drift) => format.drift = drift,
                None => misses.push((at, invocation, sets)),
            }
        }
        if !misses.is_empty() {
            let checked = check(
                cx,
                (&real, root),
                (&held, &toolchain),
                (&rustfmt, host),
                &roots,
                misses,
                remote,
            );
            for (at, result) in checked.await? {
                match result {
                    Ok(drift) => roots[at].drift = drift,
                    Err(error) => roots[at].errors.push(error),
                }
            }
        }
        // The blob of each drift is an input, so a check whose blob is gone runs again.
        for blob in roots.iter().filter_map(|format| format.drift) {
            cx.get::<PathKind>(&held.blob_path(&blob)).await?;
        }
        Ok(Formats { rustfmt, roots })
    }
}

/// What rustfmt gave for one crate root: its drift, or SR5019 when it failed.
type Checked = Result<Option<B3>, Diagnostic>;

/// Runs the check of each crate root of `misses` at once, each with a token of the pool, under the tracer. A run whose
/// trace has no gap writes its path set and its result. A crate root that rustfmt cannot check stops no other one.
async fn check(
    cx: &mut Cx<'_>,
    (real, root): (&Path, &Root),
    (held, toolchain): (&Store, &crate::toolchain::Toolchain),
    (rustfmt, host): (&Path, Vec<(OsString, OsString)>),
    roots: &[Format],
    misses: Vec<(usize, B3, Vec<PathSet>)>,
    remote: Option<Arc<store::team::Team>>,
) -> Result<Vec<(usize, Checked)>, Failure> {
    let runtime = cx.runtime();
    // The command lends its store operation, which the close of its session ends. So the rewrite of `sr fmt` and the
    // check after it use the operation of this check.
    let lent = cx.lent::<Report>().and_then(|report| report.operation.clone());
    let ends = lent.is_none();
    let shared = lent.unwrap_or_else(|| Arc::new(super::Shared::new(held.clone())));
    let begun = Arc::clone(&shared);
    let operation =
        (runtime.blocking(0, move || begun.operation()).await).map_err(|error| vec![store_error(&error)])?;
    let entered = crate::toolchain::xcode(cx).await?.map(|xcode| xcode.developer);
    let tracer = match super::TRACED {
        true => Some(Arc::new(
            trace::tracer(
                runtime,
                Arc::clone(&shared),
                (vec![toolchain.sysroot.clone()], toolchain.host.clone()),
                (entered, &host),
            )
            .await?,
        )),
        false => None,
    };
    let empty = operation.file("toml");
    let at = empty.clone();
    (runtime.blocking(0, move || std::fs::write(&at, b"")).await).map_err(|error| vec![store_error(&error)])?;
    let mut runs = Vec::with_capacity(misses.len());
    let mut prefixes = Vec::with_capacity(misses.len());
    for &(at, _, _) in &misses {
        let format = &roots[at];
        let mut env = host.clone();
        let prefix = operation.report("");
        if tracer.is_some() {
            env.retain(|(name, _)| name.to_str().is_none_or(|name| !trace::temporary(name)));
            env.extend(trace::temporaries(&operation.temporary()));
        }
        let config = format.config.as_deref().unwrap_or(&empty);
        let mut spec = spec(
            rustfmt,
            (&format.edition, config),
            Some(&format.path),
            (real, env),
            true,
        );
        if let Some(tracer) = &tracer {
            spec.observation = Some(tracer.observation(&prefix, (None, None, None), None));
        }
        prefixes.push(prefix);
        runs.push(async move {
            let token = runtime.tokens().acquire().await?;
            process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await
        });
    }
    let started = crate::sys::fs::changes_from();
    let ran = rt::all(runs).await;
    // The top of the checkout of the root names each path that a check read above the root (`trace::name`).
    let at = real.to_path_buf();
    let find = move || crate::sys::fs::checkout(&at).map(Path::to_path_buf);
    let top = match tracer.is_some() {
        true => runtime.blocking(0, find).await,
        false => None,
    };
    let mut checked = Vec::with_capacity(misses.len());
    let mut written = Vec::new();
    let workspace = store::workspace(&root.dir);
    for (((at, invocation, sets), prefix), ran) in misses.into_iter().zip(prefixes).zip(ran) {
        let format = &roots[at];
        let result = ran.map_err(|error| vec![unstarted(rustfmt, &error)])?;
        let drift = match drift(runtime, (held, &operation), (real, &format.path), &result).await? {
            Ok(drift) => drift,
            // It has no result to keep, so each run checks it again.
            Err(error) => {
                checked.push((at, Err(error)));
                cx.get::<Drift>(&real.join(&format.path)).await?;
                continue;
            }
        };
        checked.push((at, Ok(drift)));
        let keyed = match &tracer {
            Some(tracer) => {
                let (tracer, needed) = (Arc::clone(tracer), vec![real.join(&format.path)]);
                let (at, top) = (real.to_path_buf(), top.clone());
                let read = move || {
                    trace::read(
                        &tracer,
                        &prefix,
                        (&at, top.as_deref()),
                        &needed,
                        (None, None, None),
                        (
                            started,
                            trace::Scope::Compile {
                                backend: None,
                                requests: false,
                                clippy: None,
                                #[cfg(windows)]
                                draft: None,
                            },
                        ),
                    )
                };
                let mut trace = runtime.read_trace(read).await;
                let mut paths = Vec::with_capacity(trace.paths.len());
                for (name, look) in std::mem::take(&mut trace.paths) {
                    let digest = observed_digest(cx, (real, root), &name, look, Some(&trace)).await?;
                    paths.push((name, look, digest));
                }
                let observed = Observed { paths, env: Vec::new() };
                if drift.is_none()
                    && trace.purity == store::Purity::Tracked
                    && trace.drifted(&observed.paths).is_none()
                    && let Some(team) = remote.as_ref().filter(|team| team.stage.is_some())
                {
                    let team = Arc::clone(team);
                    let inputs = observed.clone();
                    runtime
                        .blocking(0, move || team.stage_pass(invocation, &inputs, 0, None))
                        .await
                        .map_err(super::team::failed)?;
                }
                let key = store::key(&invocation, &observed.digest());
                // rustfmt is a tool of the toolchain, and it runs no code of the project. So each worktree shares its
                // result, as for a compile.
                (trace.purity)
                    .key(key, &workspace)
                    .filter(|_| trace.drifted(&observed.paths).is_none())
                    .map(|key| (key, observed))
            }
            None => None,
        };
        // A check keeps its result as an action does. One that is not tracked keys no file, so its
        // answer holds only in its revision: each run checks it again, and so does the check after a rewrite.
        let Some((key, observed)) = keyed else {
            cx.get::<Drift>(&real.join(&format.path)).await?;
            continue;
        };
        let lines = vec![format!("rustfmt --check --edition {} {}", format.edition, format.path)];
        let (store, operation) = (held.clone(), Arc::clone(&operation));
        let records = runtime.blocking(0, move || -> std::io::Result<Vec<PathBuf>> {
            let mut written: Vec<PathBuf> = operation
                .observe(&store, &invocation, (sets, observed.path_set()), &lines)?
                .into_iter()
                .collect();
            written.push(operation.format(&store, &key, drift)?);
            Ok(written)
        });
        written.extend(records.await.map_err(|error| vec![store_error(&error)])?);
    }
    // The flush of the operation covers the records of the checks. A check that no command lent an operation ends its own.
    drop(operation);
    shared.keep(written);
    if ends {
        let ended = runtime.blocking(0, move || shared.end(Vec::new())).await;
        ended.map_err(|error| vec![error])?;
    }
    Ok(checked)
}

/// The drift of the check of the crate root at `path` from its `result`: none for exit 0, else the blob of the diff
/// that rustfmt printed, with each file named from the root. Rustfmt failed when it printed no diff.
async fn drift(
    runtime: &rt::Context,
    (held, operation): (&Store, &Arc<store::Operation>),
    (real, path): (&Path, &str),
    result: &ProcessResult,
) -> Result<Checked, Failure> {
    match result.status {
        Status::Exited(0) => return Ok(Ok(None)),
        Status::Exited(1) if result.stdout.bytes() > 0 => {}
        _ => return failed(&format!("rustfmt cannot check `{path}`"), result).map(Err),
    }
    let (store, operation) = (held.clone(), Arc::clone(operation));
    let mut reader = result.stdout.reader().map_err(|error| vec![store_error(&error)])?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut bytes).map_err(|error| vec![store_error(&error)])?;
    let bytes = named(&bytes, real);
    let blob = runtime
        .blocking(bytes.len(), move || operation.blob(&store, &mut bytes.as_slice()))
        .await;
    Ok(Ok(Some(blob.map_err(|error| vec![store_error(&error)])?.0)))
}

/// SR5019 with `message` and what rustfmt printed.
fn failed(message: &str, result: &ProcessResult) -> Result<Diagnostic, Failure> {
    let mut text = String::new();
    std::io::Read::read_to_string(
        &mut result.stderr.reader().map_err(|error| vec![store_error(&error)])?,
        &mut text,
    )
    .map_err(|error| vec![store_error(&error)])?;
    Ok(Diagnostic::error("SR5019", message).note(text.trim_end().to_owned()))
}

/// The diff that rustfmt printed in the root `real`, with each file below the root named from the root, with `/`.
/// rustfmt names a file by its path from its working directory, the root, so the blob of a drift is then the same in
/// each worktree, as its key is.
fn named(diff: &[u8], real: &Path) -> Vec<u8> {
    let mut named = Vec::with_capacity(diff.len());
    for line in diff.split_inclusive(|&byte| byte == b'\n') {
        match std::str::from_utf8(line).ok().and_then(|line| from_root(line, real)) {
            Some(line) => named.extend_from_slice(line.as_bytes()),
            None => named.extend_from_slice(line),
        }
    }
    named
}

/// The line `line` of a diff of rustfmt that names a file below the root `real`, with the file named from the root.
/// `None` for each other line.
fn from_root(line: &str, real: &Path) -> Option<String> {
    let (head, path, tail) = match line.strip_prefix("Diff in ") {
        Some(rest) => {
            let (path, number) = rest.strip_suffix(":\n")?.rsplit_once(':')?;
            ("Diff in ", path, format!(":{number}:\n"))
        }
        None => {
            let head = "Incorrect newline style in ";
            (head, line.strip_prefix(head)?.strip_suffix('\n')?, "\n".to_owned())
        }
    };
    // On Windows rustfmt names a file by its verbatim path, `\\?\C:\…`, and the root is plain (`sys::fs::real`).
    let path = crate::sys::fs::plain(PathBuf::from(path));
    let path = slashed(path.strip_prefix(real).ok()?);
    Some(format!("{head}{path}{tail}"))
}

/// The run of rustfmt on the crate root `path` in `real`, else on its standard input, with the edition and the
/// configuration that `settings` give, and the variables `env`: a check when `check` holds, else a rewrite of each file
/// that drifts. rustfmt reads its arguments as text, so a configuration below `real`, its working directory, goes by
/// its path from there. So a root whose path is not UTF-8 formats too.
fn spec(
    rustfmt: &Path,
    (edition, config): (&str, &Path),
    path: Option<&str>,
    (real, env): (&Path, Vec<(OsString, OsString)>),
    check: bool,
) -> ProcessSpec {
    let config = config.strip_prefix(real).unwrap_or(config);
    let mut args: Vec<OsString> = check.then(|| OsString::from("--check")).into_iter().collect();
    args.extend(["--edition", edition, "--config-path"].map(OsString::from));
    args.push(config.as_os_str().to_owned());
    args.extend(path.map(OsString::from));
    ProcessSpec {
        terminal: false,
        ..ProcessSpec::new(rustfmt.to_path_buf(), args, env, real.to_path_buf())
    }
}

/// What a run of rustfmt outside a check needs: the store operation of `shared`, which is that of the command, an
/// empty configuration in it for a crate root with none, and the variables of the host.
///
/// # Errors
///
/// SR5002 when the store fails.
async fn prepared(
    runtime: &rt::Context,
    shared: &Arc<super::Shared>,
) -> Result<(Arc<store::Operation>, PathBuf, Vec<(OsString, OsString)>), Vec<Diagnostic>> {
    let begun = Arc::clone(shared);
    let operation =
        (runtime.blocking(0, move || begun.operation()).await).map_err(|error| vec![store_error(&error)])?;
    let empty = operation.file("toml");
    std::fs::write(&empty, b"").map_err(|error| vec![store_error(&error)])?;
    let env = (HOST.iter())
        .filter_map(|name| Some((OsString::from(name), std::env::var_os(name)?)))
        .collect();
    Ok((operation, empty, env))
}

/// Rewrites each crate root of `formats` that drifts with `rustfmt` in `real`, at once, each with a token of the pool.
/// Gives the path of each crate root that it rewrote, and SR5019 for each one that rustfmt could not rewrite.
///
/// # Errors
///
/// SR5002 when the store fails, and SR5004 when rustfmt cannot start.
pub(crate) async fn rewrite(
    runtime: &rt::Context,
    formats: &Formats,
    (real, shared): (&Path, &Arc<super::Shared>),
) -> Result<(Vec<String>, Vec<(String, Diagnostic)>), Vec<Diagnostic>> {
    let (operation, empty, env) = prepared(runtime, shared).await?;
    let drifting: Vec<&Format> = formats.roots.iter().filter(|format| format.drift.is_some()).collect();
    let runs = drifting.iter().map(|format| {
        let config = format.config.as_deref().unwrap_or(&empty);
        let spec = spec(
            &formats.rustfmt,
            (&format.edition, config),
            Some(&format.path),
            (real, env.clone()),
            false,
        );
        async move {
            let token = runtime.tokens().acquire().await?;
            process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await
        }
    });
    let (mut rewritten, mut errors) = (Vec::with_capacity(drifting.len()), Vec::new());
    for (format, ran) in drifting.iter().zip(rt::all(runs.collect()).await) {
        let result = ran.map_err(|error| vec![unstarted(&formats.rustfmt, &error)])?;
        match result.status {
            Status::Exited(0) => rewritten.push(format.path.clone()),
            _ => {
                let error = failed(&format!("rustfmt cannot rewrite `{}`", format.path), &result)?;
                errors.push((format.path.clone(), error));
            }
        }
    }
    drop(operation);
    Ok((rewritten, errors))
}

/// The crate root of `roots` whose settings format the file or directory `path` below the root `dir`: the crate root at
/// `path`, else one of those in the nearest directory that holds `path`, with the latest edition. So a module takes the
/// configuration of its crate root, as `sr fmt` formats it from there. SR4003 when no directory of a crate root holds
/// `path`.
pub(crate) fn holder<T: Borrow<Format>>(
    roots: impl IntoIterator<Item = T>,
    (dir, path): (&Path, &Path),
) -> Result<T, Failure> {
    fn parent(format: &Format) -> &str {
        format.path.rsplit_once('/').map_or("", |(dir, _)| dir)
    }
    fn rank(format: &Format) -> (usize, &str) {
        (parent(format).len(), &format.edition)
    }
    let mut best: Option<T> = None;
    if let Ok(relative) = path.strip_prefix(dir) {
        for root in roots {
            let format = root.borrow();
            if relative == Path::new(&format.path) {
                return Ok(root);
            }
            if relative.starts_with(parent(format))
                && best.as_ref().is_none_or(|old| rank(old.borrow()) <= rank(format))
            {
                best = Some(root);
            }
        }
    }
    best.ok_or_else(|| {
        let message = format!("no crate root of the project holds `{}`", path.display());
        vec![Diagnostic::error("SR4003", message).help("format a file of a crate of a member")]
    })
}

/// Formats `text`, the bytes of a file of the crate root `format`, as [`rewrite`] formats the files of the crate root.
/// Gives what rustfmt printed.
///
/// # Errors
///
/// SR5002 when the store fails, SR5004 when rustfmt cannot start, and SR5019 with what rustfmt printed when it fails.
pub(crate) async fn text(
    runtime: &rt::Context,
    (rustfmt, format): (&Path, &Format),
    (real, shared): (&Path, &Arc<super::Shared>),
    text: Vec<u8>,
) -> Result<rt::Bytes, Vec<Diagnostic>> {
    let (operation, empty, env) = prepared(runtime, shared).await?;
    let config = format.config.as_deref().unwrap_or(&empty);
    let mut spec = spec(rustfmt, (&format.edition, config), None, (real, env), false);
    spec.stdin = Some(text);
    let token = runtime
        .tokens()
        .acquire()
        .await
        .map_err(|error| vec![unstarted(rustfmt, &error)])?;
    let ran = process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await;
    let result = ran.map_err(|error| vec![unstarted(rustfmt, &error)])?;
    drop(operation);
    let read = |capture: &process::Capture| {
        let reader = capture.reader().map_err(|error| vec![store_error(&error)])?;
        (runtime.buffers().read(reader, capture.bytes())).map_err(|error| vec![store_error(&error)])
    };
    if result.status != Status::Exited(0) {
        let printed = read(&result.stderr)?;
        let message = format!("rustfmt cannot format standard input as a file of `{}`", format.path);
        let error = Diagnostic::error("SR5019", message);
        return Err(vec![
            error.note(String::from_utf8_lossy(&printed).trim_end().to_owned()),
        ]);
    }
    read(&result.stdout)
}

/// SR5004: rustfmt cannot start.
fn unstarted(rustfmt: &Path, error: &std::io::Error) -> Diagnostic {
    Diagnostic::error("SR5004", format!("cannot start `{}`: {error}", rustfmt.display()))
}

persist!(Formats { rustfmt, roots });

persist!(Format {
    package,
    krate,
    kind,
    path,
    edition,
    config,
    drift,
    errors
});
