//! The run of a build script: what its output says, what it observed, and why it failed.

use std::{
    ffi::OsString,
    io::{self, BufReader, Read as _},
    path::{Path, PathBuf},
};

use super::action::{Exec, Failed, Miss, keyed};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{Cx, Failure, inputs::Shell},
    format::{
        directives::{self, Directive, Scope},
        json::Reader,
        rustc::Reported,
    },
    model::hash::FastSet,
    project::{CrateKind, check_cfg, undeclared},
    store::{Look, Observed, Purity},
    sys::{
        fs::{self, At, EntryKind, normal},
        process::{self, Capture, ProcessResult},
    },
    toolchain::{Found, Part, Symbol},
    view::{
        self,
        read::{Package as ViewPackage, Target, View},
    },
};

/// Why the run of a build script goes again at once, in its emptied output directory, with its token, before its seal.
#[derive(Debug)]
pub(super) struct Again {
    /// Each declared variable that the run lacks and that subrosa has, with its exact value (Declared variables).
    pub(super) declared: Vec<(String, OsString)>,
    /// Whether Cargo metadata needs a locked source absent from the first view.
    pub(super) sources: bool,
}

/// What a run says on its standard output.
#[derive(Debug, Default)]
pub(super) struct Said {
    pub(super) found: Found,
    /// Each warning, as Cargo renders it.
    pub(super) warnings: Vec<Reported>,
    /// Each path of `rerun-if-changed`, as the run wrote it.
    changed: Vec<String>,
    /// Each name of `rerun-if-env-changed`.
    declared: Vec<String>,
    /// Whether a diagnostic reads the resolved view. Its answer joins the observed inputs.
    facts: bool,
}

impl Exec<'_> {
    /// What the run of action `index` in `miss` said on `stdout`. A value that holds the output directory of the run or
    /// the project root keeps a symbol in its place.
    ///
    /// SR5009 for a line that is no directive, for each `error` directive, and for each directive that Cargo refuses.
    fn said(
        &self,
        index: usize,
        miss: &Miss,
        directives: Result<Vec<Directive>, directives::Invalid>,
    ) -> Result<Said, Failed> {
        let directives = directives.map_err(|invalid| {
            vec![
                self.script_failed(index, "it wrote a line that is no directive")
                    .note(format!("`{}`: {}", invalid.line, invalid.reason)),
            ]
        })?;
        let out = self.store.path(&miss.dir);
        let places = [
            (out.to_str(), Symbol::Out),
            (self.store.root().to_str(), Symbol::Store),
            (self.root.to_str(), Symbol::Root),
        ];
        let part = |text: String| part(text, &places);
        let crates = &self.abi(index).crates;
        let has = |kind: CrateKind| crates.iter().any(|&(known, _)| known == kind);
        let (mut said, mut errors) = (Said::default(), Vec::new());
        // Each custom cfg that the run declares, as `--cfg` takes it.
        let mut declared: Vec<String> = Vec::new();
        for directive in directives {
            match directive {
                Directive::Cfg(value) => said.found.cfgs.push(part(value)),
                Directive::CheckCfg(value) => {
                    let (names, bare, values) = check_cfg(&value).unwrap_or_default();
                    for name in names {
                        declared.extend(bare.then(|| name.to_owned()));
                        declared.extend(values.iter().map(|value| format!("{name}=\"{value}\"")));
                    }
                    said.found.checks.push(part(value));
                }
                Directive::Env(name, value) if name == "RUSTC_BOOTSTRAP" => {
                    let message =
                        format!("cannot set `RUSTC_BOOTSTRAP={value}`: a crate cannot change the channel of Rust");
                    // As in Cargo: a nightly does not change, so the directive is only a warning there.
                    match self.compiler(self.lowering.unit(index).0).nightly {
                        true => said.warnings.push(self.warning(index, &message)),
                        false => errors.push(message),
                    }
                }
                Directive::Env(name, value) => said.found.env.push((name, part(value))),
                Directive::Lib(value) => said.found.libs.push(part(value)),
                Directive::Search(value) => said.found.search.push(part(value)),
                Directive::LinkArg(scope, value) => {
                    let missing = match &scope {
                        Scope::All => None,
                        Scope::Cdylib => {
                            if !has(CrateKind::Cdylib) {
                                let message =
                                    "`rustc-link-arg-cdylib` applies to no crate: the package has no `cdylib`";
                                said.warnings.push(self.warning(index, message));
                            }
                            None
                        }
                        Scope::Bins => (!has(CrateKind::Bin)).then_some("a binary"),
                        Scope::Bin(name) => {
                            let named =
                                |&(kind, krate)| kind == CrateKind::Bin && self.names.read().text(krate) == name;
                            (!crates.iter().any(named)).then_some("a binary of that name")
                        }
                        Scope::Tests => (!has(CrateKind::Test)).then_some("a test"),
                        Scope::Benches => (!has(CrateKind::Bench)).then_some("a bench"),
                        Scope::Examples => (!has(CrateKind::Example)).then_some("an example"),
                    };
                    match missing {
                        Some(what) => {
                            errors.push(format!("a link argument applies to {what}, and the package has none"))
                        }
                        None => said.found.args.push((scope, part(value))),
                    }
                }
                Directive::Metadata(key, value) => said.found.metadata.push((key, part(value))),
                Directive::Warning(message) => said.warnings.push(self.warning(index, &message)),
                Directive::Error(message) => errors.push(message),
                Directive::Changed(path) => said.changed.push(path),
                Directive::EnvChanged(name) => said.declared.push(name),
            }
        }
        if !errors.is_empty() {
            let failed = self.script_failed(index, "it wrote errors");
            return Err(vec![errors.into_iter().fold(failed, Diagnostic::note)]);
        }
        let undeclared = self.undeclared_cfgs(index, &declared);
        match undeclared.is_empty() {
            true => Ok(said),
            false => Err(undeclared),
        }
    }

    /// Reports SR1014 for undeclared cfgs passed by dependents to the external package of run `index`. Checks
    /// both its manifest and run declarations in `declared`.
    fn undeclared_cfgs(&self, index: usize, declared: &[String]) -> Vec<Diagnostic> {
        let unit = &self.units.units[self.lowering.unit(index).0];
        if unit.member() {
            return Vec::new();
        }
        let names = self.names.read();
        let owner = names.text(unit.package);
        (unit.cfg.iter())
            .map(|&name| names.text(name))
            .filter(|name| !declared.iter().any(|declared| declared == name))
            .filter_map(|name| undeclared(owner, &self.abi(index).cfgs, name, &names))
            .map(|message| {
                Diagnostic::error("SR1014", message).note("neither its manifest nor its build script declares it")
            })
            .collect()
    }

    /// What the run of action `index` in `miss` said and observed, from `result`, what its process gave. Otherwise,
    /// why the run goes again at once ([`Again`]).
    pub(super) async fn ran(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &mut Miss,
        result: ProcessResult,
    ) -> Result<Result<((Observed, Purity, (Option<PathBuf>, super::trace::Opens)), Said), Again>, Failed> {
        let directives = cx
            .runtime()
            .blocking(0, move || captured_directives(&result.stdout))
            .await;
        let directives = directives.map_err(|error| {
            vec![
                self.script_failed(index, "its output does not read")
                    .note(error.to_string()),
            ]
        })?;
        let mut said = self.said(index, miss, directives)?;
        let mut commands = refused(miss, index);
        let declared = self.undeclared(cx, index, miss, &said.declared).await?;
        let sources = miss.metadata.is_none() && commands.iter().any(Refused::needs_sources);
        if sources || !declared.is_empty() {
            return Ok(Err(Again { declared, sources }));
        }
        let trace = self.trace(cx, index, miss, &[]).await?;
        let wrote = trace.as_ref().is_some_and(|trace| trace.source);
        // A nested build of the Cargo of `PATH` ran, and only the trace shows it. The user can change the script of a
        // member alone.
        let member = self.units.units[self.lowering.unit(index).0].member();
        for args in trace.iter().filter(|_| member).flat_map(|trace| &trace.cargo) {
            let command = Refused {
                args: args.clone(),
                cause: view::cargo::ANSWERED.to_owned(),
            };
            if command.nested() && commands.iter().all(|known| known.args != command.args) {
                commands.push(command);
            }
        }
        for command in commands {
            if let Some(diagnostic) = self.nested_build(cx, index, &command).await? {
                said.facts = true;
                said.warnings.push(Reported::native_warning(&diagnostic));
            } else {
                let warning = format!("ran `{}`, which fails: {} (SR5011)", command.text(), command.cause);
                said.warnings.push(self.warning(index, &warning));
            }
        }
        let (observed, purity, drifted) = self.observe_run(cx, index, miss, &said, trace).await?;
        said.found.private = self.kept_copy(cx, index, miss, wrote).await?;
        Ok(Ok(((observed, purity, drifted), said)))
    }

    /// Whether the run of action `index` in `miss` keeps the private copy of its package, which it changed: its trace
    /// shows a write below the copy (`wrote`), or the stamp of the copy changed ([`fs::stamp`]). The stamp shows the
    /// write of a program with no record. A stat of Windows has no change time, and NTFS updates the size and the times
    /// of a hard-linked file only in the entry of the link that the write went through. So on Windows only the trace
    /// shows a write that keeps the size and the times, or that goes through a link outside the copy. A copy that the
    /// run left as it was gives its place to a link to the package in the tree.
    async fn kept_copy(&self, cx: &mut Cx<'_>, index: usize, miss: &Miss, wrote: bool) -> Result<bool, Failed> {
        let Some(stamp) = miss.copy.filter(|_| !wrote) else {
            return Ok(miss.copy.is_some());
        };
        let (_, package, copy) = self.copy(index, &self.store.path(&miss.dir));
        let aside = miss.operation.file("copy");
        let job = move || match fs::stamp(&copy).at(&copy)? == stamp {
            true => fs::collapse(&package, &copy, &aside).at(&copy).map(|()| false),
            false => Ok(true),
        };
        let kept = cx.runtime().blocking(usize::MAX, job).await;
        kept.map_err(|error| vec![super::store_error(&error)])
    }

    /// Retries a failed script when it needs sources or a declared environment variable.
    /// Its final diagnostic names refused writes and omitted shell variables.
    pub(super) async fn failed_run(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &Miss,
        result: ProcessResult,
        observed: (&[PathBuf], Option<String>),
    ) -> Result<Again, Failed> {
        let (result, directives) = (cx.runtime())
            .blocking(0, move || {
                let directives = captured_directives(&result.stdout);
                (result, directives)
            })
            .await;
        let directives = directives.ok().and_then(Result::ok);
        let declared: Vec<String> = (directives.into_iter().flatten())
            .filter_map(|directive| match directive {
                Directive::EnvChanged(name) => Some(name),
                _ => None,
            })
            .collect();
        let declared = self.undeclared(cx, index, miss, &declared).await?;
        let sources = miss.metadata.is_none() && refused(miss, index).iter().any(Refused::needs_sources);
        if sources || !declared.is_empty() {
            Ok(Again { declared, sources })
        } else {
            Err(vec![self.run_failed(cx, index, miss, &result, observed).await?])
        }
    }

    /// Variables in `declared` that run `miss` lacks but subrosa has, with their exact values.
    /// A value that is not UTF-8 reaches the run as the host has it, as Cargo gives it.
    async fn undeclared(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &Miss,
        declared: &[String],
    ) -> Result<Vec<(String, OsString)>, Failure> {
        let tools = self.xcode_vars(index);
        let mut undeclared: Vec<(String, OsString)> = Vec::new();
        for name in declared {
            let got = sets(&miss.lines, name) || miss.declared.iter().any(|(known, _)| known == name);
            if got || self.given(name).is_some() || undeclared.iter().any(|(known, _)| known == name) {
                continue;
            }
            // A tool setting can already carry this value, including the selected developer directory.
            cx.get::<Shell>(name).await?;
            if let Some(value) = cx.shell(name)
                && super::link::xcode_var(&tools, name).flatten().as_ref() != Some(&value)
            {
                undeclared.push((name.clone(), value));
            }
        }
        Ok(undeclared)
    }

    /// The inputs that the run of action `index` in `miss` observed, its purity, a path that its trace shows
    /// changed while it ran, and what the open of each read gave of its file. Each `rerun-if-changed` path is package-relative or absolute, with a file digest or
    /// directory tree. Each `rerun-if-env-changed` variable includes its received value unless the invocation sets it.
    /// With no trace or directive, the run keys its package tree.
    pub(super) async fn observe_run(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &Miss,
        said: &Said,
        trace: Option<super::trace::Trace>,
    ) -> Result<(Observed, Purity, (Option<PathBuf>, super::trace::Opens)), Failure> {
        let package = self.run_dir(index);
        let mut named: Vec<&Path> = said.changed.iter().map(Path::new).collect();
        if trace.is_none() && named.is_empty() && said.declared.is_empty() {
            named.push(Path::new("."));
        }
        let store = self.store.path("");
        let top = match named.is_empty() {
            true => None,
            false => self.checkout(cx).await,
        };
        let mut paths: Vec<(OsString, Look, _)> = Vec::with_capacity(named.len());
        let mut seen = FastSet::default();
        for path in named {
            let absolute = package.join(path);
            if absolute.starts_with(&store) {
                continue;
            }
            let name = super::trace::dependency((&self.root, top.as_deref()), &package, path);
            // The kind decides the query of the path, so its own stat records no dependency.
            let look = match cx.runtime().metadata(absolute).await {
                (_, Ok(metadata)) if metadata.kind == EntryKind::Dir => Look::Tree,
                _ => Look::Content,
            };
            if seen.insert(name.clone()) {
                let digest = self.digest(cx, &name, look).await?;
                paths.push((name, look, digest));
            }
        }
        // Declared variables retain the run's effective values in environment-layer order. Uses host values, then
        // declared run values, then Xcode tools supplied by subrosa.
        let tools = self.xcode_vars(index);
        let mut env: Vec<(String, Option<B3>)> = Vec::new();
        for name in &said.declared {
            if !sets(&miss.lines, name) && env.iter().all(|(known, _)| known != name) {
                let declared = (miss.declared.iter()).find_map(|(known, value)| (known == name).then(|| value.clone()));
                let tool = || super::link::xcode_var(&tools, name).flatten();
                let value = self.given(name).unwrap_or_else(|| declared.or_else(tool));
                env.push((name.clone(), keyed(&value)));
            }
        }
        let (answers, placed) = self.answers(cx, index, miss).await?;
        paths.extend(answers);
        if said.facts {
            let query = OsString::from(
                view::cargo::Ask::Metadata {
                    selection: Default::default(),
                    deps: false,
                    at: String::new(),
                }
                .text(),
            );
            if !paths
                .iter()
                .any(|(name, look, _)| *look == Look::Answer && *name == query)
            {
                let digest = self.digest(cx, &query, Look::Answer).await?;
                paths.push((query, Look::Answer, digest));
            }
        }
        let bound = |purity: Purity| match placed || self.bound(index) {
            true => purity.in_workspace(),
            false => purity,
        };
        // The run is a program of the project, so it keys each variable that it gets, read by name or not.
        let supplied = self.supplied(index, trace.as_ref().map(|trace| &trace.variables));
        env.extend(self.variables(index, &supplied, &env));
        if let Some(trace) = &trace {
            self.withhold(
                cx,
                index,
                trace.asked_by_code.iter().filter(|name| !got(miss, &env, name)),
            );
        }
        let (purity, drifted) = match trace {
            None => (bound(Purity::Tracked), (None, super::trace::Opens::default())),
            Some(mut trace) => {
                // A metadata result keys its own fields even when a directive already keyed this file's content.
                let separate = |kind| match kind {
                    Look::Search | Look::Served | Look::Sdk | Look::Metadata(_) => Some(kind),
                    _ => None,
                };
                let mut known: FastSet<_> = (paths.iter())
                    .map(|(name, look, _)| (name.clone(), separate(*look)))
                    .collect();
                for (name, look) in std::mem::take(&mut trace.paths) {
                    if known.insert((name.clone(), separate(look))) {
                        let digest =
                            super::action::observed_digest(cx, (&self.root, &self.project), &name, look, Some(&trace))
                                .await?;
                        paths.push((name, look, digest));
                    }
                }
                let drifted = trace.drifted(&paths).map(|name| super::trace::path(&self.root, name));
                for (name, look) in std::mem::take(&mut trace.system) {
                    let name = OsString::from(name);
                    if known.insert((name.clone(), separate(look))) {
                        let digest = self.digest(cx, &name, look).await?;
                        paths.push((name, look, digest));
                    }
                }
                if cfg!(target_os = "macos")
                    && trace.missing_child
                    && let Purity::Impure(reason) = &mut trace.purity
                {
                    let at = self.lowering.unit(index).0;
                    let unit = &self.units.units[at];
                    let names = self.names.read();
                    reason.insert_str(0, &format!("package `{}` has ", names.text(unit.package)));
                    if !unit.member() {
                        reason.push_str(". Dependency path `");
                        reason.push_str(&self.units.path(&names, at));
                        reason.push('`');
                    }
                }
                (bound(trace.purity), (drifted, trace.opens))
            }
        };
        self.trial_files(&mut paths);
        Ok((Observed { paths, env }, purity, drifted))
    }

    /// SR5009: the run of action `index` in `miss` ended with `result`, which is no success. The diagnostic holds each
    /// path of `refused_writes` that its write rule refused, and the head of its standard output and error. A run that ran
    /// `$CARGO` gives SR5011 with each command: each one failed, so it is the cause.
    async fn run_failed(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &Miss,
        result: &ProcessResult,
        (refused_writes, missing): (&[PathBuf], Option<String>),
    ) -> Result<Diagnostic, Failure> {
        if let Some(cause) = super::exhausted(result.memory) {
            return Ok(self.script_failed(index, &cause));
        }
        let commands = refused(miss, index);
        if !commands.is_empty() {
            let unit = &self.units.units[self.lowering.unit(index).0];
            let package = self.names.read().text(unit.package).to_owned();
            let message = format!("the build script of `{package}` failed after it ran Cargo");
            let mut failed = Diagnostic::error("SR5011", message);
            let mut nested = false;
            for command in &commands {
                if let Some(mut diagnostic) = self.nested_build(cx, index, command).await? {
                    failed.message = std::mem::take(&mut diagnostic.message);
                    failed.notes.append(&mut diagnostic.notes);
                    failed.help.append(&mut diagnostic.help);
                    nested = true;
                } else {
                    failed = failed.note(format!("it ran `{}`, which failed: {}", command.text(), command.cause));
                }
            }
            if nested {
                return Ok(failed);
            }
            // A command that only Cargo runs, as `cargo build`, needs a declaration in its place.
            return Ok(match commands
                .iter()
                .any(|command| command.cause == crate::view::cargo::ANSWERED)
            {
                true => failed
                    .note("subrosa answers only `metadata`, `locate-project`, and `--version`, so each other command failed")
                    .help("declare built files with `artifact` in `[deps]`, `[test-deps]`, or `[build-deps]`"),
                false => failed,
            });
        }
        let mut failed = self.script_failed(index, &result.status.ended(None));
        if let Some(refusal) = self.refusal(index, refused_writes) {
            failed = failed.note(refusal);
        }
        for (stream, capture) in [("output", &result.stdout), ("error", &result.stderr)] {
            if let Some(head) = head(capture) {
                failed = failed.note(format!("its standard {stream} begins:\n{head}"));
            }
        }
        failed.notes.extend(missing);
        // A run that found no standard library of a target that the view lacks names the key that adds it.
        if let Ok(stderr) = result.stderr.reader() {
            let outline = cx.get::<crate::project::Load>(&self.project).await?;
            let std = (outline.settings.toolchain.as_ref()).map_or(&[][..], |toolchain| &toolchain.std);
            let sysroot = &self.compiler(self.lowering.unit(index).0).sysroot;
            let installed = sysroot.starts_with(self.store.toolchains(""));
            if let Some((note, help)) = crate::toolchain::lacked_std(stderr, sysroot, installed.then_some(std)) {
                failed = failed.note(note).help(help);
            }
        }
        Ok(failed)
    }

    /// A nested command's artifact recipe. The resolved view supplies package facts only at this boundary.
    async fn nested_build(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        command: &Refused,
    ) -> Result<Option<Diagnostic>, Failure> {
        if command.cause != view::cargo::ANSWERED || !command.nested() {
            return Ok(None);
        }
        let facts = cx.get::<view::Facts>(&self.project).await?;
        let Some(view) = view::read::shared(&facts) else {
            return Ok(None);
        };
        let unit = &self.units.units[self.lowering.unit(index).0];
        let dir = self.run_dir(index);
        let names = self.names.read();
        let consumer = view
            .packages
            .iter()
            .find(|package| package.name == names.text(unit.package) && normal(&view.root.join(&package.dir)) == dir);
        let consumer = consumer.or_else(|| {
            view.packages.iter().find(|package| {
                package.name == names.text(unit.package) && normal(&view.store.join(&package.dir)) == dir
            })
        });
        let Some(consumer) = consumer else {
            return Ok(None);
        };
        let host = &self.lowering.compiler(unit).facts[0].1.target;
        Ok(Some(nested_need(command, consumer, &view, &dir, host)))
    }

    /// SR5009: the build script of action `index` failed, for `reason`.
    fn script_failed(&self, index: usize, reason: &str) -> Diagnostic {
        let at = self.lowering.unit(index).0;
        let unit = &self.units.units[at];
        let package = self.names.read().text(unit.package).to_owned();
        let failed = Diagnostic::error("SR5009", format!("the build script of `{package}` failed: {reason}"));
        // A dependency names where it is in the build.
        match unit.member() {
            true => failed,
            false => failed.note(format!(
                "`{package}` is a dependency: {}",
                self.units.path(&self.names.read(), at)
            )),
        }
    }

    /// Renders build-script warning `message` for action `index` in Cargo form: `warning: <package>@<version>:
    /// <message>`. Uses rustc colors and diagnostic structure. Each control character of the message becomes U+FFFD,
    /// so the text of a dependency cannot add its own escape sequences.
    fn warning(&self, index: usize, message: &str) -> Reported {
        let unit = &self.units.units[self.lowering.unit(index).0];
        let version = self.lowering.version(self.lowering.unit(index).0);
        let package = self.names.read().text(unit.package).to_owned();
        let message: String = (message.chars())
            .map(|c| if c.is_control() { '\u{fffd}' } else { c })
            .collect();
        let message = format!("{package}@{version}: {message}");
        let rendered = format!("\u{1b}[1m\u{1b}[33mwarning\u{1b}[0m\u{1b}[1m:\u{1b}[0m {message}\n");
        Reported::warning(&message, &rendered)
    }

    /// The facts of the package of action `index`.
    fn abi(&self, index: usize) -> &crate::toolchain::lower::Abi {
        let unit = self.lowering.unit(index).0;
        &self.lowering.abi[self.lowering.package[unit] as usize]
    }

    /// The directory of the package of action `index`.
    fn run_dir(&self, index: usize) -> PathBuf {
        self.package_dir(self.lowering.unit(index).0, &self.names.read())
    }
}

/// Converts `text` to a discovered part. Replaces the first matching place with its symbol: run output directory,
/// store root, or project root. When two places start at one offset, the longer wins. The output directory lies in
/// the store. A test's store lies in its root.
fn part(mut text: String, places: &[(Option<&str>, Symbol)]) -> Part {
    let first = (places.iter())
        .filter_map(|&(path, symbol)| Some((text.find(path?)?, std::cmp::Reverse(path?.len()), symbol)))
        .min_by_key(|&(at, len, _)| (at, len));
    let at = first.and_then(|(at, std::cmp::Reverse(len), symbol)| {
        text.replace_range(at..at + len, "");
        #[cfg(windows)]
        text.replace_range(at.., &text.get(at..)?.replace('\\', "/"));
        Some((u32::try_from(at).ok()?, symbol))
    });
    Part { text, at }
}

/// Whether the process of `miss` got the variable `name`: its invocation sets it, or `env`, each variable that its record
/// keys, holds a value of it.
pub(super) fn got(miss: &Miss, env: &[(String, Option<B3>)], name: &str) -> bool {
    let holds = |(known, value): &(String, Option<B3>)| value.is_some() && process::same_variable(known, name);
    sets(&miss.lines, name) || env.iter().any(holds)
}

/// Whether the invocation, as the text `lines`, sets the variable `name`.
fn sets(lines: &[String], name: &str) -> bool {
    (lines.iter()).any(|line| {
        line.strip_prefix('$')
            .and_then(|line| line.split_once('='))
            .is_some_and(|(set, _)| set == name)
    })
}

/// The first 4 KiB of `capture` as text, without white space at its end, or `None` when it is empty.
pub(super) fn head(capture: &Capture) -> Option<String> {
    let mut bytes = Vec::new();
    capture
        .reader()
        .and_then(|reader| reader.take(4096).read_to_end(&mut bytes))
        .ok()?;
    let text = String::from_utf8_lossy(&bytes).trim_end().to_owned();
    (!text.is_empty()).then_some(text)
}

fn captured_directives(capture: &Capture) -> io::Result<Result<Vec<Directive>, directives::Invalid>> {
    directives::read(BufReader::new(capture.reader()?))
}

/// The command report for action `index` in `miss`, in the reports of the operation. subrosa as `$CARGO` writes one
/// command's arguments per line.
pub(super) fn cargo_report(miss: &Miss, index: usize) -> PathBuf {
    let file = format!("{index}.cargo");
    match &miss.metadata {
        Some(view) => view.reports.join(file),
        None => miss.operation.reports().join(file),
    }
}

/// Report lines for action `index` in `miss` that start with `mark`, in order, without duplicates. `+`
/// marks answered `$CARGO` queries. `-` marks unsupported Cargo commands, followed by a tab and cause.
pub(super) fn reported(miss: &Miss, index: usize, mark: char) -> Vec<String> {
    let report = std::fs::read_to_string(cargo_report(miss, index)).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    for line in report.lines().filter_map(|line| line.strip_prefix(mark)) {
        if !lines.iter().any(|known| known == line) {
            lines.push(line.to_owned());
        }
    }
    lines
}

/// One Cargo command that subrosa refused, or that ran a nested build, with its argument boundaries and its cause.
#[derive(Debug)]
struct Refused {
    args: Vec<String>,
    cause: String,
}

impl Refused {
    fn needs_sources(&self) -> bool {
        self.args.first().is_some_and(|word| word == "metadata") && self.cause.ends_with(view::cargo::NEEDS_SOURCES)
    }

    /// Whether its first word requests a nested build.
    fn nested(&self) -> bool {
        self.args
            .first()
            .is_some_and(|word| matches!(word.as_str(), "build" | "rustc" | "check" | "run" | "test" | "install"))
    }

    /// The command as the diagnostic displays it.
    fn text(&self) -> String {
        format!("cargo {}", self.args.join(" ").replace(['\t', '\n', '\r'], " "))
    }
}

/// The selectors of one nested Cargo command. Each value retains its argument boundary.
#[derive(Default)]
struct Nested<'a> {
    manifest: Option<&'a str>,
    package: Option<&'a str>,
    target: Option<&'a str>,
    profile: Option<&'a str>,
    kind: Option<&'a str>,
    krate: Option<&'a str>,
    lib: bool,
    features: Vec<&'a str>,
    no_default_features: bool,
}

impl<'a> Nested<'a> {
    fn of(command: &'a Refused) -> Self {
        let mut need = Self::default();
        let mut args = command.args.iter().skip(1).map(String::as_str);
        while let Some(arg) = args.next() {
            let (option, inline) = arg
                .split_once('=')
                .filter(|_| arg.starts_with("--"))
                .map_or((arg, None), |(option, value)| (option, Some(value)));
            let mut value = || inline.or_else(|| args.next());
            match option {
                "--manifest-path" => need.manifest = value(),
                "-p" | "--package" => need.package = value(),
                "--target" => need.target = value(),
                "--profile" => need.profile = value(),
                "--release" => need.profile = Some("release"),
                "--lib" => need.lib = true,
                "-F" | "--features" => {
                    let list = value().unwrap_or_default().split([',', ' ']);
                    need.features.extend(list.filter(|name| !name.is_empty()));
                }
                "--no-default-features" => need.no_default_features = true,
                "--bin" | "--example" => {
                    need.kind = Some(if option == "--bin" { "bin" } else { "example" });
                    need.krate = value();
                }
                "--crate-type" if command.args.first().is_some_and(|verb| verb == "rustc") => need.kind = value(),
                _ => {}
            }
        }
        need
    }
}

/// A generated project's artifact recipe. Dependency package names select each recipe.
struct Builder {
    name: &'static str,
    kind: CrateKind,
    target: Option<&'static str>,
    table: &'static str,
    package: Option<&'static str>,
    own: bool,
}

const BUILDERS: &[Builder] = &[
    Builder {
        name: "substrate-wasm-builder",
        kind: CrateKind::Cdylib,
        target: Some("wasm32v1-none"),
        table: "deps",
        package: None,
        own: true,
    },
    Builder {
        name: "risc0-build",
        kind: CrateKind::Bin,
        target: Some("riscv32im-risc0-zkvm-elf"),
        table: "build-deps",
        package: None,
        own: false,
    },
    Builder {
        name: "sp1-build",
        kind: CrateKind::Bin,
        target: Some("riscv64im-succinct-zkvm-elf"),
        table: "build-deps",
        package: None,
        own: false,
    },
    Builder {
        name: "aya-build",
        kind: CrateKind::Bin,
        target: Some("bpfel-unknown-none"),
        table: "build-deps",
        package: None,
        own: false,
    },
    Builder {
        name: "proc-macro-test",
        kind: CrateKind::ProcMacro,
        target: None,
        table: "deps",
        package: Some("proc-macro-test-impl"),
        own: false,
    },
];

/// The actual package name of a dependency, independent of its alias.
fn dependency(dep: &view::read::Dep) -> Option<&str> {
    match &dep.target {
        Target::Crate => None,
        Target::Member(name) | Target::External(name, ..) => Some(name),
    }
}

/// Whether an unqualified Cargo package selector names this package and its version.
fn selected(package: &ViewPackage, spec: &str) -> bool {
    let Some(selector) = crate::project::CargoId::parse(spec).filter(|selector| selector.source.is_none()) else {
        return false;
    };
    selector.name == package.name
        && selector.version.is_none_or(|_| {
            package.version.as_ref().is_some_and(|actual| {
                crate::format::semver::Version::parse(actual)
                    .is_ok_and(|actual| selector.selects(&package.name, &actual))
            })
        })
}

/// A package selected by this command, when its known facts identify exactly one package.
fn nested_package<'v>(
    need: &Nested<'_>,
    consumer: &'v ViewPackage,
    view: &'v View,
    cwd: &Path,
) -> Option<&'v ViewPackage> {
    let manifest = need.manifest.map(|path| normal(&cwd.join(path)));
    let mut packages = view.packages.iter().filter(|package| {
        if package.tree {
            return false;
        }
        if let Some(spec) = need.package {
            return selected(package, spec);
        }
        if let Some(manifest) = &manifest {
            let root = if package.tree { &view.store } else { &view.root };
            return normal(&root.join(&package.dir).join("Cargo.toml")) == *manifest;
        }
        if let Some(krate) = need.krate {
            return package
                .crates
                .iter()
                .any(|candidate| candidate.name == krate && Some(candidate.kind.as_str()) == need.kind);
        }
        package.dir == consumer.dir && package.name == consumer.name
    });
    let package = packages.next()?;
    packages.next().is_none().then_some(package)
}

/// The guest package directories declared by risc0's metadata, relative to the consumer.
fn methods(metadata: &str) -> Vec<String> {
    let Some(mut reader) = Reader::new(metadata.as_bytes()).ok() else {
        return Vec::new();
    };
    if reader.next_event().ok() != Some(Some(crate::format::json::Event::ObjectStart)) {
        return Vec::new();
    }
    while let Ok(Some(crate::format::json::Event::Key(key))) = reader.next_event() {
        if !key.is("risc0") {
            if reader.skip_value().is_err() {
                break;
            }
            continue;
        }
        if reader.next_event().ok() != Some(Some(crate::format::json::Event::ObjectStart)) {
            break;
        }
        while let Ok(Some(crate::format::json::Event::Key(key))) = reader.next_event() {
            if key.is("methods") {
                return reader.next_strings().unwrap_or_default();
            }
            if reader.skip_value().is_err() {
                break;
            }
        }
        break;
    }
    Vec::new()
}

impl Builder {
    /// The known package behind this builder's generated project.
    fn package<'v>(&self, consumer: &'v ViewPackage, view: &'v View) -> Option<&'v ViewPackage> {
        if self.own {
            return Some(consumer);
        }
        if let Some(name) = self.package {
            return view.member(name);
        }
        if self.name == "risc0-build" {
            let dirs = methods(consumer.metadata.as_deref().unwrap_or("{}"));
            let mut packages = view.packages.iter().filter(|package| {
                dirs.iter().any(|dir| {
                    normal(&view.root.join(&consumer.dir).join(dir)) == normal(&view.root.join(&package.dir))
                })
            });
            let package = packages.next()?;
            return packages.next().is_none().then_some(package);
        }
        None
    }
}

impl Nested<'_> {
    /// The selected artifact kind, before a builder recipe supplies its fallback.
    fn artifact_kind(&self, package: &ViewPackage) -> Option<CrateKind> {
        self.kind
            .and_then(|kind| CrateKind::ALL.into_iter().find(|known| known.as_str() == kind))
            .or_else(|| {
                let kinds: Vec<_> = package
                    .crates
                    .iter()
                    .filter(|krate| {
                        if self.lib {
                            matches!(krate.kind.as_str(), "cdylib" | "staticlib")
                        } else {
                            matches!(krate.kind.as_str(), "bin" | "cdylib" | "staticlib" | "proc-macro")
                        }
                    })
                    .collect();
                let kind = if self.lib {
                    kinds
                        .iter()
                        .find(|krate| krate.kind == "cdylib")
                        .or_else(|| kinds.first())
                } else if kinds.iter().all(|krate| krate.kind == kinds[0].kind) {
                    kinds.first()
                } else {
                    None
                }?;
                CrateKind::ALL.into_iter().find(|known| known.as_str() == kind.kind)
            })
    }

    /// The manifest declaration and variable read for the selected package and artifact.
    fn artifact_help(
        &self,
        mut diagnostic: Diagnostic,
        consumer: &ViewPackage,
        package: &ViewPackage,
        view: &View,
        builder: Option<&Builder>,
        (kind, host): (CrateKind, &str),
    ) -> Diagnostic {
        let target = self
            .target
            .or_else(|| builder.and_then(|builder| builder.target))
            .unwrap_or(host);
        let table = builder.map_or("build-deps", |builder| builder.table);
        let own = package.name == consumer.name && package.dir == consumer.dir;
        let alias = if own {
            format!("{}-{}", package.name, kind.as_str())
        } else {
            package.name.clone()
        };
        let mut fields = Vec::new();
        if own {
            fields.push(format!("package = {}", crate::format::toml::quote(&package.name)));
        }
        if !package.member {
            fields.push(format!(
                "path = {}",
                crate::format::toml::quote(&normal(&view.root.join(&package.dir)).to_string_lossy())
            ));
        }
        let mut built = package.crates.iter().filter(|krate| krate.kind == kind.as_str());
        let krate = self.krate.unwrap_or_else(|| match (built.next(), built.next()) {
            (Some(krate), None) => &krate.name,
            (Some(_), Some(_)) => "<name>",
            (None, _) => &package.name,
        });
        let artifact = if self.krate.is_some() {
            format!("{}:{krate}", kind.as_str())
        } else {
            kind.as_str().to_owned()
        };
        fields.push(format!("artifact = {}", crate::format::toml::quote(&artifact)));
        fields.push(format!("target = {}", crate::format::toml::quote(target)));
        if self.no_default_features {
            fields.push("default-features = false".to_owned());
        }
        if !self.features.is_empty() {
            fields.push(format!(
                "features = {}",
                crate::format::toml::string_array(&self.features)
            ));
        }
        if own && builder.is_some_and(|builder| builder.own) {
            fields.push(format!(
                "when = {}",
                crate::format::toml::quote("cfg(not(target_family = \"wasm\"))")
            ));
        }
        let file = if consumer.dir.is_empty() {
            crate::MANIFEST.to_owned()
        } else {
            format!("{}/{}", consumer.dir, crate::MANIFEST)
        };
        let variable = crate::toolchain::lower::artifact_variable(kind, &alias, krate);
        diagnostic = diagnostic
            .note(format!(
                "it builds the `{}` of `{}` for `{target}`",
                kind.as_str(),
                package.name
            ))
            .help(format!(
                "declare the file in `{file}`:\n[{table}]\n{} = {{ {} }}",
                crate::format::toml::key(&alias),
                fields.join(", ")
            ))
            .help(format!(
                "read its path with `{}({})`",
                // Only the run of a build script gets the variables of its package.
                if table == "deps" { "env!" } else { "std::env::var" },
                crate::format::toml::quote(&variable)
            ));
        if self.no_default_features || !self.features.is_empty() {
            diagnostic = diagnostic.note(format!(
                "a build gives `{}` one set of features for `{target}`, so another set needs a package of its own",
                package.name
            ));
        }
        if own && !builder.is_some_and(|builder| builder.own) {
            diagnostic =
                diagnostic.help("add `when` that excludes the artifact target, so the package does not need itself");
        }
        if kind == CrateKind::ProcMacro {
            diagnostic =
                diagnostic.note("The proc-macro artifact is native. Cargo's artifact dependencies do not provide it.");
        } else {
            diagnostic = diagnostic.note("Cargo with `-Z bindeps` sets the same artifact variable");
        }
        diagnostic
    }
}

/// The copyable artifact declaration and variable read for a refused build.
fn nested_need(command: &Refused, consumer: &ViewPackage, view: &View, cwd: &Path, host: &str) -> Diagnostic {
    let need = Nested::of(command);
    let builder = BUILDERS.iter().find(|builder| {
        consumer
            .deps
            .iter()
            .any(|dep| dep.class == "build" && dependency(dep) == Some(builder.name))
    });
    let mut package = nested_package(&need, consumer, view, cwd);
    if package.is_none() {
        package = builder.and_then(|builder| builder.package(consumer, view));
    }
    let mut diagnostic = Diagnostic::warning(
        "SR5011",
        format!("the build script of `{}` runs a nested build of Cargo", consumer.name),
    )
    .note(format!("it ran `{}`", command.text()));
    if let Some(profile) = need.profile {
        diagnostic = diagnostic.note(format!(
            "it requests Cargo profile `{profile}`. The artifact uses the selected native profile"
        ));
    }
    let Some(package) = package else {
        if let Some(builder) = builder {
            diagnostic = diagnostic.note(format!(
                "builder `{}` writes the project or selects a package that the resolved view does not identify",
                builder.name
            ));
        } else {
            diagnostic = diagnostic.note("the command selects a generated project or an unknown package");
            let builders: Vec<_> = consumer
                .deps
                .iter()
                .filter(|dep| dep.class == "build")
                .filter_map(dependency)
                .map(|name| format!("`{name}`"))
                .collect();
            if !builders.is_empty() {
                diagnostic = diagnostic.note(format!("its build dependencies are {}", builders.join(", ")));
            }
        }
        return diagnostic
            .help("add the package to the workspace, then declare its built file with `artifact` in `[build-deps]`");
    };
    let kind = need
        .artifact_kind(package)
        .or_else(|| builder.map(|builder| builder.kind));
    let Some(kind) = kind.filter(|kind| {
        matches!(
            kind,
            CrateKind::Bin | CrateKind::Cdylib | CrateKind::Staticlib | CrateKind::ProcMacro
        )
    }) else {
        return diagnostic.note(format!("it selects package `{}`", package.name)).help(
            "select its binary, cdylib, staticlib, or proc-macro, then declare it with `artifact` in `[build-deps]`",
        );
    };
    need.artifact_help(diagnostic, consumer, package, view, builder, (kind, host))
}

/// Unsupported Cargo commands from action `index` in `miss`, with causes. Preserves report order and removes
/// duplicates.
fn refused(miss: &Miss, index: usize) -> Vec<Refused> {
    reported(miss, index, '-')
        .into_iter()
        .map(|line| {
            let (words, cause) = line.split_once('\t').unwrap_or((&line, crate::view::cargo::ANSWERED));
            let args = Reader::new(words.as_bytes())
                .ok()
                .and_then(|mut reader| reader.next_strings())
                .unwrap_or_else(|| vec![words.to_owned()]);
            Refused {
                args,
                cause: cause.to_owned(),
            }
        })
        .collect()
}
