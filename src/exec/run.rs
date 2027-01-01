//! The run of a build script: what its output says, what it observed, and why it failed.

use std::{
    ffi::OsString,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

use super::action::{self, Exec, Failed, Miss, Seen};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        Cx, Failure,
        inputs::{DirEntries, RealPath},
    },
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
        process::{Capture, ProcessResult},
    },
    toolchain::{Found, Part, Symbol},
    view::{
        self,
        read::{Package as ViewPackage, Target, View},
    },
};

/// What a run says on its standard output.
#[derive(Debug, Default)]
pub(super) struct Said {
    pub(super) found: Found,
    /// Each warning, as Cargo renders it.
    pub(super) warnings: Vec<Reported>,
    /// Each path of `rerun-if-changed`, as the run wrote it.
    changed: Vec<String>,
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
                // As with Cargo, the script of a registry or git package warns only its author, who can change it.
                Directive::Warning(_) if self.others(index) => {}
                Directive::Warning(message) => said.warnings.push(self.warning(index, &message)),
                Directive::Error(message) => errors.push(message),
                Directive::Changed(path) => said.changed.push(path),
                Directive::EnvChanged(_) => {}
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

    /// What the run of action `index` in `miss` observed and said, from `result`, what its process gave, or `None` when it
    /// must start again: it lacks a variable of the shell ([`Exec::lacks`]), a source ([`Exec::lacks_sources`]), or a home
    /// of its own ([`Exec::homeless`]).
    pub(super) async fn ran(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &mut Miss,
        result: ProcessResult,
    ) -> Result<Option<(Seen, Said)>, Failed> {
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
        if self.lacks_sources(index, miss) {
            return Ok(None);
        }
        if let Some(task) = self.units.generator(index) {
            let dir = self.out_dir(&self.names.read(), index, &self.store.path(&miss.dir));
            let paths = task.outputs.clone();
            cx.runtime()
                .blocking(0, move || {
                    for path in paths {
                        let file = Path::new(&path);
                        let valid = crate::sys::fs::confined(&dir, &dir, file)
                            .and_then(|name| std::fs::symlink_metadata(dir.join(name)));
                        if !valid.is_ok_and(|metadata| metadata.is_file()) {
                            return Err(path);
                        }
                    }
                    Ok(())
                })
                .await
                .map_err(|path| {
                    vec![Diagnostic::error(
                        "SR5003",
                        format!("task `{}` did not produce a regular file at `{path}`", task.name),
                    )]
                })?;
        }
        let declared = env_changed(&directives);
        let mut trace = self.trace(cx, index, miss, &[]).await?;
        let refused_writes = (trace.as_mut()).map_or_else(Vec::new, |trace| std::mem::take(&mut trace.refused));
        let refused_writes = action::refused(refused_writes, &miss.rule.0, &miss.rule.1);
        if self.homeless(index, miss, &refused_writes) {
            return Ok(None);
        }
        // The run is a program of the project, so it keys each variable that it gets, read by name or not.
        let read = self.supplied(index, trace.as_ref().map(|trace| &trace.variables));
        let env = (self.variables(cx, (index, miss), &declared, trace.as_ref(), read)).await?;
        let Some(env) = env else {
            return Ok(None);
        };
        let mut said = self.said(index, miss, directives)?;
        let wrote = trace.as_ref().is_some_and(|trace| trace.source);
        // The trace shows each nested build, by `$CARGO` or by the Cargo of `PATH`, and a proxy of rustup starts it twice.
        // The user can change the script of a member alone. No workspace can hold a project of the temporary directory.
        let member = self.units.units[self.lowering.unit(index).0].member();
        let temporary = miss.operation.temporary();
        let probe = |args| (Nested::of(args).manifest).is_some_and(|path| Path::new(path).starts_with(&temporary));
        let mut commands: Vec<&[String]> = Vec::new();
        for args in trace.iter().filter(|_| member).flat_map(|trace| &trace.cargo) {
            if builds(args) && !probe(args) && !commands.contains(&&**args) {
                commands.push(args);
            }
        }
        for args in commands {
            if let Some(diagnostic) = self.nested_build(cx, index, args).await? {
                said.facts = true;
                said.warnings.push(Reported::native_warning(&diagnostic));
            }
        }
        if let Some(refusal) = self.refusal(index, &refused_writes) {
            let at = self.lowering.unit(index).0;
            let package = self.names.read().text(self.units.units[at].package).to_owned();
            let warning = format!("the build script of `{package}` passed, but {refusal}");
            let warning = Diagnostic::warning("SR5087", warning)
                .note(format!(
                    "`{package}` is a dependency: {}",
                    self.units.path(&self.names.read(), at)
                ))
                .help("when a later step misses the file, this write is the cause");
            said.warnings.push(Reported::native_warning(&warning));
        }
        let named = !declared.is_empty();
        let seen = (self.observe_run(cx, index, miss, (&said, named, env), trace)).await?;
        said.found.private = self.kept_copy(cx, index, miss, wrote).await?;
        Ok(Some((seen, said)))
    }

    /// Keeps compiler outputs until the next attempt of this script.
    pub(super) async fn restart_programs(&self, cx: &mut Cx<'_>, index: usize, miss: &Miss) {
        let Some([new, _]) = &miss.programs else { return };
        let new = new.clone();
        let out = self.out_dir(&self.names.read(), index, &self.store.path(&miss.dir));
        let store = self.store.path("");
        let save = move || super::programs::restart(&new, &store, &out);
        cx.runtime().blocking(0, save).await;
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

    /// SR5009 for the failed run of action `index` in `miss`, with each path of `refused` that its write rule refused, or
    /// `None` when it must start again, as in [`Exec::ran`]. `missing` holds each variable that its trace shows, with whether
    /// only late code asked for it.
    pub(super) async fn failed_run(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &Miss,
        result: ProcessResult,
        (refused, missing): (&[PathBuf], &[(String, bool)]),
    ) -> Result<Option<Diagnostic>, Failure> {
        let (result, directives) = (cx.runtime())
            .blocking(0, move || {
                let directives = captured_directives(&result.stdout);
                (result, directives)
            })
            .await;
        let declared = directives
            .map(|directives| env_changed(&directives))
            .unwrap_or_default();
        let asked = (declared.iter().map(|name| (name, false))).chain(missing.iter().map(|(name, late)| (name, *late)));
        if self.lacks(cx, index, asked) || self.lacks_sources(index, miss) || self.homeless(index, miss, refused) {
            return Ok(None);
        }
        self.run_failed(cx, index, &result, refused).await.map(Some)
    }

    /// Whether run `index` in `miss` must start again with the complete Cargo metadata: it asked `$CARGO` for a locked
    /// source that its first view does not hold.
    fn lacks_sources(&self, index: usize, miss: &Miss) -> bool {
        miss.metadata.is_none() && !reported(miss, index, '-').is_empty() && self.complete.borrow_mut().insert(index)
    }

    /// Capture the named inputs of the active target. A source directory includes dot files and nested packages.
    /// The normal source tree omits both. Keep each listing, so an addition invalidates a saved result.
    pub(super) async fn dependency_files(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        paths: &mut Vec<(OsString, Look, Option<B3>)>,
    ) -> Result<(), Failure> {
        let run = self.lowering.runs[index - self.lowering.package.len()];
        let mut files = self.units.files_of(run).peekable();
        if files.peek().is_none() {
            return Ok(());
        }
        let mut remaining = crate::format::MAX_BYTES;
        let top = self.checkout(cx).await;
        for (source, file) in files {
            let dir = self.package_at(&self.names.read(), source.index(), None, Path::new(""));
            let path = dir.join(&file.path);
            let refuse = |reason: &str| {
                let message = format!("dependency input `{}` at `{}` {reason}", file.name, path.display());
                vec![self.script_failed(index, &message)]
            };
            let root = cx.get::<RealPath>(&dir).await?;
            let found = cx.get::<RealPath>(&path).await?;
            let Some(real) = found.as_ref() else {
                return Err(refuse("is missing"));
            };
            if !root.as_deref().is_some_and(|base| real.starts_with(base)) {
                return Err(refuse("leaves its package"));
            }
            let (_, metadata) = cx.runtime().metadata(path.clone()).await;
            let kind = metadata.map_err(|e| refuse(&e.to_string()))?.kind;
            let mut pending = |entry: PathBuf, kind| {
                let name = super::trace::name((&self.root, top.as_deref()), &entry);
                remaining = remaining
                    .checked_sub(name.len() + 32)
                    .ok_or_else(|| refuse("exceeds the record size"))?;
                Ok::<_, Failure>((entry, kind, name))
            };
            let mut stack = vec![pending(path.clone(), kind)?];
            while let Some((entry, kind, name)) = stack.pop() {
                let look = match kind {
                    EntryKind::File => Look::Content,
                    EntryKind::Dir => {
                        let children = cx.get::<DirEntries>(&entry).await?;
                        let Some(children) = children.as_ref() else {
                            return Err(refuse("changed while reading"));
                        };
                        for child in children {
                            stack.push(pending(entry.join(child.name), child.kind)?);
                        }
                        Look::Entries
                    }
                    EntryKind::Other => return Err(refuse("contains an entry that is not a file or directory")),
                };
                let digest = self
                    .digest(cx, &name, look)
                    .await?
                    .ok_or_else(|| refuse("changed while reading"))?;
                paths.push((name, look, Some(digest)));
            }
        }
        Ok(())
    }

    /// The inputs that the run of action `index` in `miss` observed, its purity, a path that its trace shows
    /// changed while it ran, and what the open of each read gave of its file. `env` holds its variables, and `named` whether
    /// a directive names one. Each `rerun-if-changed` path is package-relative or absolute, with a file digest or directory
    /// tree. With no trace or directive, the run keys its package tree.
    pub(super) async fn observe_run(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        miss: &mut Miss,
        (said, named, env): (&Said, bool, Vec<(String, Option<B3>)>),
        trace: Option<super::trace::Trace>,
    ) -> Result<Seen, Failure> {
        let package = self.run_dir(index);
        let mut changed: Vec<&Path> = said.changed.iter().map(Path::new).collect();
        if trace.is_none() && changed.is_empty() && !named {
            changed.push(Path::new("."));
        }
        let store = self.store.path("");
        let top = match changed.is_empty() {
            true => None,
            false => self.checkout(cx).await,
        };
        let mut paths = std::mem::take(&mut miss.source_files);
        paths.reserve(changed.len());
        let mut seen: FastSet<_> = paths.iter().map(|(name, ..)| name.clone()).collect();
        for path in changed {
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
        // A script can get its checkout path without reading a file. An incomplete trace proves no portable result.
        let bound = self.bound(index);
        let local = placed
            || bound
                && trace.as_ref().is_none_or(|trace| {
                    miss.team.is_none()
                        || trace.asked.environ
                        || trace.asked.place
                        || trace.asked.loaded
                        || self
                            .unkeyed_env(index)
                            .paths
                            .iter()
                            .any(|(path, _)| trace.variables.contains(path))
                });
        if trace.is_none()
            && let Some(team) = &miss.team
        {
            team.portable.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        let bound = |purity: Purity, network: bool| match purity {
            purity if local => purity.in_workspace(),
            // Such a script knows no path of its checkout. So a file that it downloaded serves each checkout of this
            // machine, as it serves each later build of the one that ran it.
            Purity::Local(_) if network && self.others(index) => Purity::ToolBound,
            purity => purity,
        };
        let (purity, drifted) = match trace {
            None => (bound(Purity::Tracked, false), (None, super::trace::Opens::default())),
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
                (bound(trace.purity, trace.external_socket), (drifted, trace.opens))
            }
        };
        self.trial_files(&mut paths);
        Ok((Observed { paths, env }, purity, drifted))
    }

    /// SR5009: the run of action `index` ended with `result`, which is no success. The diagnostic holds each path of
    /// `refused_writes` that its write rule refused, and the end of its standard output and error.
    async fn run_failed(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        result: &ProcessResult,
        refused_writes: &[PathBuf],
    ) -> Result<Diagnostic, Failure> {
        if let Some(cause) = super::exhausted(result.memory) {
            return Ok(self.script_failed(index, &cause));
        }
        let mut failed = self.script_failed(index, &result.status.ended(None));
        if let Some(refusal) = self.refusal(index, refused_writes) {
            failed = failed.note(refusal);
        }
        for (stream, end) in [("output", result.stdout.end()), ("error", result.stderr.end())] {
            if !end.is_empty() {
                failed = failed.note(format!("its standard {stream} ends:\n{end}"));
            }
        }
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

    /// SR5011 for the nested build `args` of the script of action `index`, with its artifact recipe. The resolved view
    /// supplies package facts only at this boundary. `None` when that view does not hold the package of the script.
    async fn nested_build(
        &self,
        cx: &mut Cx<'_>,
        index: usize,
        args: &[String],
    ) -> Result<Option<Diagnostic>, Failure> {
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
        Ok(Some(nested_need(args, consumer, &view, &dir, host)))
    }

    /// SR5009 names the failed script or task and the cause.
    fn script_failed(&self, index: usize, reason: &str) -> Diagnostic {
        if let Some(task) = self.units.generator(index) {
            return Diagnostic::error("SR5009", format!("task `{}` failed: {reason}", task.name));
        }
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
        let unit = if self.units.generator(index).is_some() {
            let run = index - self.units.units.len();
            if self.units.generators[run].1.is_none() {
                return self.root.clone();
            }
            self.lowering.runs[run].1.index()
        } else {
            self.lowering.unit(index).0
        };
        self.package_dir(unit, &self.names.read())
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

fn captured_directives(capture: &Capture) -> io::Result<Result<Vec<Directive>, directives::Invalid>> {
    directives::read(BufReader::new(capture.reader()?))
}

/// Each name of `rerun-if-env-changed`.
fn env_changed(directives: &Result<Vec<Directive>, directives::Invalid>) -> Vec<String> {
    (directives.iter().flatten())
        .filter_map(|directive| match directive {
            Directive::EnvChanged(name) => Some(name.clone()),
            _ => None,
        })
        .collect()
}

/// The command report for action `index` in `miss`, in the reports of the operation. subrosa as `$CARGO` writes one
/// line for each question ([`view::cargo::serve`]).
pub(super) fn cargo_report(miss: &Miss, index: usize) -> PathBuf {
    let file = format!("{index}.cargo");
    match &miss.metadata {
        Some(view) => view.reports.join(file),
        None => miss.operation.reports().join(file),
    }
}

/// Report lines for action `index` in `miss` that start with `mark`, in order, without duplicates. `+` marks each answered
/// `$CARGO` query, and `-` one that lacked a source of the lock.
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

/// Whether the Cargo command `args` builds. With `-- --version` or `-- --print <fact>`, rustc answers and compiles
/// nothing, other than for the two facts of a link.
fn builds(args: &[String]) -> bool {
    let has = |words: &[&str]| {
        let mut asked = args
            .iter()
            .skip_while(|arg| *arg != "--")
            .flat_map(|arg| arg.split('='));
        asked.any(|word| words.contains(&word))
    };
    let answers = has(&["--version", "-V", "-vV", "--print"]) && !has(&["native-static-libs", "link-args"]);
    (args.first()).is_some_and(|word| matches!(word.as_str(), "build" | "rustc" | "check" | "run" | "test" | "install"))
        && !(args[0] == "rustc" && answers)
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
    fn of(command: &'a [String]) -> Self {
        let mut need = Self::default();
        let mut args = command.iter().skip(1).map(String::as_str);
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
                "--crate-type" if command.first().is_some_and(|verb| verb == "rustc") => need.kind = value(),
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
        let runtime = own && builder.is_some_and(|builder| builder.own);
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
        let first = built.next();
        let library = if runtime && first.is_none() {
            package.crates.iter().find(|krate| krate.kind == "lib")
        } else {
            None
        };
        let krate = self.krate.unwrap_or_else(|| match (first, built.next()) {
            (Some(krate), None) => &krate.name,
            (Some(_), Some(_)) => "<name>",
            (None, _) => library.map_or(&package.name, |krate| &krate.name),
        });
        let artifact = if self.krate.is_some() {
            format!("{}:{krate}", kind.as_str())
        } else {
            kind.as_str().to_owned()
        };
        fields.push(format!("artifact = {}", crate::format::toml::quote(&artifact)));
        fields.push(format!("target = {}", crate::format::toml::quote(target)));
        if self.no_default_features || runtime {
            fields.push("default-features = false".to_owned());
        }
        if !self.features.is_empty() {
            fields.push(format!(
                "features = {}",
                crate::format::toml::string_array(&self.features)
            ));
        }
        if runtime {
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
        if library.is_some() {
            diagnostic = diagnostic.help(format!(
                "set the library kinds in `{file}`:\n[crates.{}]\nkind = [\"lib\", \"cdylib\"]",
                crate::format::toml::key(krate)
            ));
        }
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
        if !own {
            diagnostic = diagnostic
                .help("use `[domains.<name>]` in the root `subrosa.toml` for a separate compiler, target or profile");
        } else if !runtime {
            diagnostic =
                diagnostic.help("add `when` that excludes the artifact target, so the package does not need itself");
        } else if let Some(profile) = self.profile {
            diagnostic = diagnostic.help(format!(
                "set the profile for all crates of this target in the root `subrosa.toml`:\n[target.{}]\nprofile = {}",
                crate::format::toml::key(target),
                crate::format::toml::quote(profile)
            ));
        }
        if kind == CrateKind::ProcMacro {
            diagnostic =
                diagnostic.note("The proc-macro artifact is native. Cargo's artifact dependencies do not provide it.");
        } else if !own {
            diagnostic = diagnostic.note("Cargo with `-Z bindeps` sets the same artifact variable");
        }
        diagnostic
    }
}

/// The copyable artifact declaration and variable read that replace the nested build `command`.
fn nested_need(command: &[String], consumer: &ViewPackage, view: &View, cwd: &Path, host: &str) -> Diagnostic {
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
    .note(format!(
        "it ran `cargo {}`",
        command.join(" ").replace(['\t', '\n', '\r'], " ")
    ));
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
