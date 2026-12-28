//! `sr query`: the declared view and the configuration, for people or as JSON
//! Lines (the schema is in `ops::query`). Scoping filters what prints from the
//! one loaded project. Nothing is copied.

use std::{
    fmt::Write as _,
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format,
    args::Parsed,
    fail,
    live::{Live, Stream},
    records, surface,
    term::duration,
};
use crate::{
    diagnostic::Diagnostic,
    engine::Counts,
    engine::inputs::Variables,
    exec::Feed,
    format::json::Writer,
    model::Interner,
    ops::query::{self, Answer, Declared, Request, Run, State},
    project::{
        Dep, DepClass, Package, Project, Source, Target,
        config::{self, Origin, Setting},
    },
    sys::{fs::slashed, rt},
    toolchain::Basis,
    view,
};

/// What `sr query` prints: packages (or crates) filtered by name, and one
/// field of each package.
struct Scope<'p> {
    package: Option<&'p str>,
    krate: Option<&'p str>,
    field: Option<&'p str>,
    explain: bool,
}

/// What a query reads from the command line and the environment, and what its operation counts.
pub(super) struct Inputs {
    pub(super) env: Variables,
    pub(super) set: Vec<(String, String)>,
    pub(super) counts: Arc<Counts>,
}

impl Inputs {
    pub(super) fn request(&self) -> Request<'_> {
        Request {
            start: Path::new("."),
            env: &self.env,
            set: &self.set,
            explain: false,
            counts: &self.counts,
            locked: false,
            held: None,
            worker: query::Worker::Never,
            verify_reuse: false,
        }
    }
}

/// The environment and `--set` overrides a query reads, with `--offline` as `--set offline=true` and `--jobs <n>` as
/// `--set jobs=<n>`. A variable whose value is not valid UTF-8 is an error only when subrosa reads it (SR0016).
pub(super) fn inputs(parsed: &Parsed) -> Result<Inputs, Failed> {
    let env = Variables::of_process();
    let mut set = Vec::new();
    for (opt, value) in &parsed.options {
        if opt.long == surface::OFFLINE.long {
            set.push(("offline".to_owned(), "true".to_owned()));
        }
        if opt.long == surface::JOBS.long {
            set.push(("jobs".to_owned(), value.clone().unwrap_or_default()));
        }
        if opt.long != surface::SET.long {
            continue;
        }
        let value = value.as_deref().unwrap_or_default();
        let Some((key, value)) = value.split_once('=') else {
            let diagnostic = Diagnostic::error("SR0004", format!("`{value}` is not a valid value for `--set`"))
                .help("write `--set <key>=<value>`");
            return Err(fail(diagnostic, EXIT_USAGE));
        };
        set.push((key.to_owned(), value.to_owned()));
    }
    Ok(Inputs {
        env,
        set,
        counts: Arc::default(),
    })
}

/// Writes a `config` record for each key of the root manifest that `--set` gives, because no file of the project names it.
pub(super) fn overrides(parsed: &Parsed, stdout: &mut impl Write) -> Result<(), Failed> {
    let mut set = inputs(parsed)?.set;
    let machine = config::machine_keys(&set);
    set.retain(|key| !machine.contains(key));
    let mut settings = Vec::new();
    config::apply(&mut settings, &set).map_err(|errors| (errors, EXIT_FAILED))?;
    let mut line = Writer::new();
    for setting in &settings {
        // A closed output ends the results. It is not a failure.
        if records::line(stdout, &mut line, |w| setting_members(w, setting)).is_err() {
            break;
        }
    }
    Ok(())
}

/// The value of `--target`: the name of a built-in target. subrosa reads no target specification file yet.
pub(super) fn target(parsed: &Parsed) -> Result<Option<&str>, Failed> {
    let target = parsed.value("target");
    if let Some(target) = target.filter(|target| {
        target.is_empty()
            || target.ends_with(".json")
            || !target
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    }) {
        let diagnostic = Diagnostic::error("SR0004", format!("`{target}` is not the name of a built-in target"))
            .help("subrosa does not read a target specification file yet");
        return Err(fail(diagnostic, EXIT_USAGE));
    }
    if let Some(name) = target {
        crate::toolchain::portable::split(name).map_err(|errors| (errors, EXIT_FAILED))?;
    }
    Ok(target)
}

/// `sr query`.
pub(super) async fn declared(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let explain = parsed.flag("explain");
    let request = Request {
        explain,
        ..inputs.request()
    };
    let scope = Scope {
        package: parsed.value("package"),
        krate: parsed.value("crate"),
        field: parsed.value("field"),
        explain,
    };
    let skeleton = parsed.value("view") == Some("skeleton");
    if let Some((opt, _)) = (parsed.options.iter()).find(|(opt, _)| match skeleton {
        true => ["package", "crate", "field", "target", "explain"].contains(&opt.long),
        false => opt.long == "out",
    }) {
        let help = match skeleton {
            true => "remove it, or remove `--view skeleton`",
            false => "add `--view skeleton`, or remove it",
        };
        let diagnostic = Diagnostic::error("SR0004", format!("`--{}` does not apply to this view", opt.long));
        return Err(fail(diagnostic.help(help), EXIT_USAGE));
    }
    if skeleton {
        let Some(out) = parsed.value("out") else {
            let diagnostic = Diagnostic::error("SR0003", "`--view skeleton` needs `--out <dir>`")
                .help("name the directory of the files, such as `--out skeleton`");
            return Err(fail(diagnostic, EXIT_USAGE));
        };
        return self::skeleton(
            runtime,
            (&request, Path::new(out)),
            format,
            environment,
            (stdout, stderr),
        )
        .await;
    }
    if parsed.value("view") == Some("resolved") {
        return resolved(
            runtime,
            (parsed, &request, &scope),
            format,
            environment,
            (stdout, stderr),
        )
        .await;
    }
    let context_view = parsed.value("view") == Some("contexts");
    if context_view && (scope.krate.is_some() || scope.field.is_some()) {
        let error = Diagnostic::error(
            "SR0004",
            "crate and field restrictions do not apply to feature contexts",
        )
        .help("remove `--crate` and `--field`");
        return Err(fail(error, EXIT_USAGE));
    }
    let operation = Operation::start("Querying", format, environment, &inputs.counts);
    let target = target(parsed)?;
    let answer = query::declared(runtime, &request, if context_view { None } else { target }).await;
    let elapsed = operation.end();
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    let declared = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    let written = if context_view {
        let contexts = crate::plan::contexts(&declared.project, target).map_err(|errors| (errors, EXIT_FAILED))?;
        context_records(stdout, &contexts, scope.package, format).map_err(|_| Stop::Closed)
    } else {
        match format {
            Format::Human => human(stdout, &declared, &answer.run, &scope),
            Format::Json => json(stdout, &declared, &answer.run, &scope),
        }
    };
    match written {
        // A closed output ends the results. It is not a failure.
        Ok(()) | Err(Stop::Closed) => {}
        Err(Stop::Failed(errors)) => return Err((errors, EXIT_FAILED)),
    }
    summary(stderr, format, "query", elapsed, &inputs.counts);
    Ok(())
}

/// `sr query --view skeleton --out <dir>`: writes each file of the skeleton below `out`, which it makes when it is not
/// there. It removes no other file of `out`. SR0020 for a file that it cannot write.
async fn skeleton(
    runtime: &rt::Context,
    (request, out): (&Request<'_>, &Path),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let operation = Operation::start("Querying", format, environment, request.counts);
    let answer = query::skeleton(runtime, request).await;
    let (files, elapsed) = operation.answer(answer, (stdout, stderr))?;
    for (path, bytes) in &files {
        let file = out.join(path);
        let written =
            (file.parent().map_or(Ok(()), std::fs::create_dir_all)).and_then(|()| std::fs::write(&file, bytes));
        if let Err(error) = written {
            let diagnostic = Diagnostic::error("SR0020", format!("cannot write `{}`: {error}", file.display()));
            return Err(fail(diagnostic, EXIT_FAILED));
        }
    }
    if format == Format::Human {
        let written = super::term::count(files.len(), "file");
        writeln!(stderr, "Finished query in {} · {written} written", duration(elapsed)).unwrap_or_default();
    }
    Ok(())
}

/// Renders declared policy requests. They carry no compiled facts or generation authority.
fn context_records(
    stdout: &mut impl Write,
    contexts: &[crate::plan::Context],
    package: Option<&str>,
    format: Format,
) -> io::Result<()> {
    for context in contexts {
        if package.is_some_and(|package| package != context.request.packages[0]) {
            continue;
        }
        match format {
            Format::Human => writeln!(stdout, "{}", context.label())?,
            Format::Json => stdout.write_all(records::context(context).as_bytes())?,
        }
    }
    Ok(())
}

/// `sr query --view resolved` output. Gives JSON Lines, or human text with the declared view and each
/// solution record. SR0004 for an option that scopes the declared view.
async fn resolved(
    runtime: &rt::Context,
    (parsed, request, scope): (&Parsed, &Request<'_>, &Scope<'_>),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    if let Some((opt, _)) =
        (parsed.options.iter()).find(|(opt, _)| ["package", "crate", "field", "target"].contains(&opt.long))
    {
        let diagnostic = Diagnostic::error("SR0004", format!("`--{}` scopes the declared view only", opt.long))
            .help("remove it, or remove `--view resolved`");
        return Err(fail(diagnostic, EXIT_USAGE));
    }
    let operation = Operation::start("Querying", format, environment, request.counts);
    let answer = query::resolved(runtime, request).await;
    let elapsed = operation.end();
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    // The moves of a lock that the run wrote come first.
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let (declared, facts) = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    let written = match format {
        Format::Json => stdout.write_all(facts.as_bytes()).map_err(Stop::from),
        Format::Human => human(stdout, &declared, &answer.run, scope).and_then(|()| records(stdout, &facts)),
    };
    match written {
        // A closed output ends the results. It is not a failure.
        Ok(()) | Err(Stop::Closed) => {}
        Err(Stop::Failed(errors)) => return Err((errors, EXIT_FAILED)),
    }
    summary(stderr, format, "query", elapsed, request.counts);
    Ok(())
}

/// Each record of each solution in `facts`, for people: its domain, then one line for each record.
fn records(out: &mut impl Write, facts: &str) -> Result<(), Stop> {
    let view = view::read::read(facts).unwrap_or_default();
    let mut domain = None;
    for record in &view.records {
        if domain != Some(&record.domain) {
            writeln!(out, "domain {}", record.domain)?;
            domain = Some(&record.domain);
        }
        writeln!(out, "  {} {}  {}", record.name, record.version, source(&record.source))?;
    }
    Ok(())
}

/// `sr query config`.
pub(super) async fn config(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let explain = parsed.flag("explain");
    let request = Request {
        explain,
        ..inputs.request()
    };
    let operation = Operation::start("Querying", format, environment, &inputs.counts);
    let answer = query::config(runtime, &request).await;
    let (settings, elapsed) = operation.answer(answer, (stdout, stderr))?;
    let mut line = Writer::new();
    for setting in &settings {
        let written = match format {
            Format::Human if explain => writeln!(
                stdout,
                "{} = {}  # {}",
                setting.key,
                setting.toml(),
                origin(&setting.origin)
            ),
            Format::Human => writeln!(stdout, "{} = {}", setting.key, setting.toml()),
            Format::Json => records::line(stdout, &mut line, |w| setting_members(w, setting)),
        };
        // A closed output ends the results. It is not a failure.
        if written.is_err() {
            break;
        }
    }
    summary(stderr, format, "query config", elapsed, &inputs.counts);
    Ok(())
}

/// `sr query toolchain`.
pub(super) async fn toolchain(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let operation = Operation::start("Querying", format, environment, &inputs.counts);
    let answer = query::toolchain(runtime, &request).await;
    let (toolchain, elapsed) = operation.answer(answer, (stdout, stderr))?;
    let written = match format {
        Format::Human => {
            let (origin, name) = view::origin(&toolchain);
            let identity = &toolchain.identity;
            let capabilities = |has: bool| view::capabilities(&toolchain, has).collect::<Vec<_>>().join(" ");
            let commit = [identity.field("commit-hash"), identity.field("commit-date")];
            let mut rows = vec![
                (
                    "origin",
                    format!("{origin} {}", name.unwrap_or_default()).trim_end().to_owned(),
                ),
                ("rustc", toolchain.rustc.display().to_string()),
                ("sysroot", toolchain.sysroot.display().to_string()),
                ("release", toolchain.release.to_string()),
                ("commit", commit.into_iter().flatten().collect::<Vec<_>>().join(" ")),
                ("host", toolchain.host.clone()),
                ("llvm", identity.field("LLVM version").unwrap_or_default().to_owned()),
                ("identity", identity.digest().to_string()),
            ];
            match &identity.basis {
                Basis::Installed(archive) => rows.push(("archive", archive.to_string())),
                Basis::Local { binary, manifest, .. } => {
                    let manifest =
                        manifest.map_or_else(|| "none: the identity is local".to_owned(), |digest| digest.to_string());
                    rows.extend([("binary", binary.to_string()), ("manifest", manifest)]);
                }
            }
            rows.extend([("capabilities", capabilities(true)), ("missing", capabilities(false))]);
            rows.iter()
                .try_for_each(|(key, value)| writeln!(stdout, "{key:<12} {value}"))
        }
        Format::Json => records::line(stdout, &mut Writer::new(), |w| view::toolchain(w, &toolchain)),
    };
    // A closed output ends the results. It is not a failure.
    written.unwrap_or_default();
    summary(stderr, format, "query toolchain", elapsed, &inputs.counts);
    Ok(())
}

/// `sr query inventory <format>`: one document of `format`, which a dependency tool reads from a file. It holds the
/// packages of each lock of the project ([`merged`](crate::resolve::inventory::merged)), or of the lock that `--lock`
/// names. A GitHub snapshot gives one manifest for each lock. JSON gives the document as an `inventory` record.
/// `SOURCE_DATE_EPOCH` sets the time that a document states, else the clock does. In GitHub Actions, a GitHub snapshot
/// also names the commit and the job from the variables of the run, so GitHub takes it as it is. SR1016 when
/// `SOURCE_DATE_EPOCH` is no count of seconds, and SR0004 for a `--lock` that names no lock.
pub(super) async fn inventory(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let now = match inputs.env.vars.get("SOURCE_DATE_EPOCH") {
        Some(text) => text.parse().map_err(|_| {
            let message = format!("`SOURCE_DATE_EPOCH` is no count of seconds since the Unix epoch: `{text}`");
            fail(Diagnostic::error("SR1016", message), EXIT_FAILED)
        })?,
        None => crate::resolve::instant(),
    };
    let time = crate::format::toml::Datetime::utc(now).to_string();
    let request = Request {
        locked: parsed.flag("locked"),
        ..inputs.request()
    };
    let lock = parsed.value("lock");
    let operation = Operation::start("Querying", format, environment, &inputs.counts);
    let answer = query::inventory(runtime, &request, lock).await;
    let elapsed = operation.end();
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    // The moves of a lock that the run wrote come first.
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let mut inventories = answer.result.map_err(|errors| {
        let code = if errors.iter().any(|error| error.code == "SR0004") {
            EXIT_USAGE
        } else {
            EXIT_FAILED
        };
        (errors, code)
    })?;
    if let Some(lock) = lock {
        inventories.retain(|(file, _)| file == lock);
    }
    // The document names the root lock, the first one, and holds the packages of each lock.
    let file = inventories.first().map_or("", |(file, _)| file.as_str());
    let kind = parsed.args[0].as_str();
    let document = match kind {
        "github" => {
            let manifests: Vec<(&str, &_)> = inventories.iter().map(|(file, items)| (file.as_str(), items)).collect();
            let var = |name: &str| inputs.env.vars.get(name).map(String::as_str);
            let run = match (var("GITHUB_SHA"), var("GITHUB_REF"), var("GITHUB_RUN_ID")) {
                (Some(sha), Some(reference), Some(id)) => Some(crate::resolve::inventory::Run {
                    sha,
                    reference,
                    id,
                    correlator: format!(
                        "{} {}",
                        var("GITHUB_WORKFLOW").unwrap_or_default(),
                        var("GITHUB_JOB").unwrap_or_default()
                    ),
                }),
                _ => None,
            };
            crate::resolve::inventory::github(&manifests, &time, run.as_ref())
        }
        "cyclonedx" => crate::resolve::inventory::cyclonedx(file, &crate::resolve::inventory::merged(&inventories)),
        _ => crate::resolve::inventory::spdx(file, &crate::resolve::inventory::merged(&inventories), &time),
    };
    let line = match format {
        Format::Human => document + "\n",
        Format::Json => records::inventory(kind, file, &document),
    };
    // A closed output ends the results. It is not a failure.
    stdout.write_all(line.as_bytes()).unwrap_or_default();
    summary(stderr, format, "query inventory", elapsed, &inputs.counts);
    Ok(())
}

/// A running operation: its start time, its live line on a terminal, the stream of the events of a build, and where
/// it reports.
pub(super) struct Operation {
    started: Instant,
    live: Option<Live>,
    stream: Option<Stream>,
    format: Format,
    environment: Environment,
}

impl Operation {
    pub(super) fn start(verb: &'static str, format: Format, environment: Environment, counts: &Arc<Counts>) -> Self {
        Self::rendering(verb, format, environment, counts, None)
    }

    /// As [`Operation::start`], for a build that renders its events: on the live line, or as JSON records on stdout.
    /// Returns the feed of the events when a reader takes it. JSON always has one.
    pub(super) fn build(
        verb: &'static str,
        format: Format,
        environment: Environment,
        counts: &Arc<Counts>,
    ) -> (Self, Option<Arc<Feed>>) {
        // GitHub annotations name each file of rustc below the root of the header, as JSON records do.
        let feed = Arc::new(Feed::new(format == Format::Json || environment.github.is_some()));
        let operation = Self::rendering(verb, format, environment, counts, Some(&feed));
        let read = operation.live.is_some() || operation.stream.is_some();
        (operation, read.then_some(feed))
    }

    fn rendering(
        verb: &'static str,
        format: Format,
        environment: Environment,
        counts: &Arc<Counts>,
        feed: Option<&Arc<Feed>>,
    ) -> Self {
        // A build renders each diagnostic as it comes, also when stderr is not a terminal. Each command warns of a long
        // machine admission wait (SR5029), on stderr for people and as a `waiting` record in JSON. JSON has no live line.
        let live = match format {
            Format::Human => Live::start(verb, Arc::clone(counts), (environment, format), feed.cloned()),
            Format::Json => Live::start(
                verb,
                Arc::clone(counts),
                (
                    Environment {
                        live: false,
                        ..environment
                    },
                    format,
                ),
                None,
            ),
        };
        let stream = (format == Format::Json)
            .then(|| feed.cloned())
            .flatten()
            .map(Stream::start);
        Self {
            started: environment.started(),
            live,
            stream,
            format,
            environment,
        }
    }

    /// Erases the live line, writes each event record that remains, and returns the elapsed time.
    pub(super) fn end(self) -> Duration {
        drop(self.live);
        drop(self.stream);
        self.started.elapsed()
    }

    /// [`Operation::end`], then the report of each warning of `answer`. Gives its result and the elapsed time.
    pub(super) fn answer<T>(
        self,
        answer: Answer<T>,
        out: (&mut impl Write, &mut String),
    ) -> Result<(T, Duration), Failed> {
        let (format, environment) = (self.format, self.environment);
        let elapsed = self.end();
        super::reports(&answer.warnings, format, environment, out);
        Ok((answer.result.map_err(|errors| (errors, EXIT_FAILED))?, elapsed))
    }
}

/// The summary line for people. JSON output has no summary.
pub(super) fn summary(stderr: &mut String, format: Format, command: &str, elapsed: Duration, counts: &Counts) {
    if format == Format::Human {
        writeln!(
            stderr,
            "Finished {command} in {} · {} checked, {} read",
            duration(elapsed),
            counts.statted(),
            counts.read()
        )
        .unwrap_or_default();
    }
}

fn origin(origin: &Origin) -> String {
    match origin {
        Origin::Default => "default".to_owned(),
        Origin::File(path) => format!("file {}", path.display()),
        Origin::Env(name) => format!("env {name}"),
        Origin::Set => "--set".to_owned(),
        Origin::Fallback(reason) => format!("default: {reason}"),
    }
}

fn setting_members(w: &mut Writer, setting: &Setting) {
    w.key("type");
    w.string("config");
    w.key("key");
    w.string(&setting.key);
    w.key("value");
    w.string(&setting.value);
    w.key("origin");
    w.string(&origin(&setting.origin));
}

/// Why rendering stopped before its end.
enum Stop {
    /// The output closed, which ends the results.
    Closed,
    /// A package from the state file did not decode.
    Failed(Vec<Diagnostic>),
}

impl From<io::Error> for Stop {
    fn from(_: io::Error) -> Self {
        Self::Closed
    }
}

/// Renders each package in scope. It decodes one package at a time and drops it before the next, so rendering
/// holds one package. Decoding interns names, so the names guard is taken after it.
fn each_package(
    project: &Project,
    scope: &Scope<'_>,
    mut render: impl FnMut(&Interner, &Package, usize) -> io::Result<()>,
) -> Result<(), Stop> {
    for (encoded, &domain) in project.packages.iter().zip(&project.package_domains) {
        let package = encoded.decode().map_err(Stop::Failed)?;
        let names = project.names.read();
        if scope.package.is_none_or(|name| names.text(package.name) == name) {
            render(&names, &package, domain)?;
        }
    }
    Ok(())
}

fn json(out: &mut impl Write, declared: &Declared, run: &Run, scope: &Scope<'_>) -> Result<(), Stop> {
    let project = &declared.project;
    let mut line = Writer::new();
    records::line(out, &mut line, |w| {
        let target = declared
            .platforms
            .as_ref()
            .map(|platforms| platforms.target.target.as_str());
        view::header(w, "declared", &declared.identity, &project.root, target, view::MISSING);
    })?;
    each_package(project, scope, |n, package, domain| {
        if let Some(name) = scope.krate {
            for krate in package.crates.iter().filter(|krate| n.text(krate.name) == name) {
                records::line(out, &mut line, |w| view::krate(w, n, package, krate))?;
            }
            return Ok(());
        }
        let admits = |dep: &Dep| (declared.platforms.as_ref()).is_none_or(|platforms| platforms.admits(dep));
        records::line(out, &mut line, |w| {
            view::package(w, n, (&project.domains, domain), package, scope.field, &admits);
        })
    })?;
    let names = project.names.read();
    let n = &*names;
    if scope.package.is_none() && scope.krate.is_none() && scope.field.is_none() {
        for domain in &project.domains {
            records::line(out, &mut line, |w| view::domain(w, n, domain))?;
        }
    }
    if scope.explain {
        records::line(out, &mut line, |w| run_members(w, run))?;
    }
    Ok(())
}

/// A source as one line: `registry crates-io`, `git <url> tag v1`, `path ../x`.
fn source(source: &Source) -> String {
    match source {
        Source::Registry(name) => format!("registry {name}"),
        Source::Git { url, reference } => {
            let (what, value) = view::git_ref(reference);
            format!("git {url} {what} {value}")
        }
        Source::Path(path) => format!("path {path}"),
    }
}

fn state(state: &State) -> String {
    match state {
        State::Off => "off".to_owned(),
        State::Fresh => "fresh".to_owned(),
        State::Loaded(path) => format!("loaded {}", path.display()),
        State::Discarded(path, reason) => format!("discarded {}: {reason}", path.display()),
    }
}

fn run_members(w: &mut Writer, run: &Run) {
    w.key("type");
    w.string("run");
    w.key("state");
    w.string(&state(&run.state));
    w.key("recomputed");
    w.strings(&run.recomputed);
    w.key("reread");
    w.strings(&run.reread);
    w.key("statted");
    w.u64(run.statted);
    w.key("read");
    w.u64(run.read);
    w.key("parsed");
    w.u64(run.parsed);
}

fn human(out: &mut impl Write, declared: &Declared, run: &Run, scope: &Scope<'_>) -> Result<(), Stop> {
    let project = &declared.project;
    each_package(project, scope, |n, package, _| {
        if let Some(name) = scope.krate {
            for krate in package.crates.iter().filter(|krate| n.text(krate.name) == name) {
                writeln!(
                    out,
                    "{} {} {} ({})",
                    n.text(package.name),
                    krate.kind.as_str(),
                    n.text(krate.name),
                    n.text(krate.path)
                )?;
            }
            return Ok(());
        }
        let dir = if package.dir.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            slashed(&package.dir)
        };
        writeln!(
            out,
            "{}  {dir}  edition {}",
            n.text(package.name),
            package.edition.as_str()
        )?;
        let shows = |field: &str| scope.field.is_none_or(|wanted| wanted == field);
        if shows("crates") {
            for krate in &package.crates {
                writeln!(
                    out,
                    "  {} {}  {}",
                    krate.kind.as_str(),
                    n.text(krate.name),
                    n.text(krate.path)
                )?;
            }
        }
        if shows("deps") {
            let admits = |dep: &&Dep| {
                declared
                    .platforms
                    .as_ref()
                    .is_none_or(|platforms| platforms.admits(dep))
            };
            for dep in package.deps.iter().filter(admits) {
                let target = match &dep.target {
                    Target::Crate(index) => {
                        format!(
                            "crate {}",
                            package.crates.get(*index).map_or("?", |krate| n.text(krate.name))
                        )
                    }
                    Target::Member(name) => format!("member {}", n.text(*name)),
                    Target::External(requirement) => format!(
                        "{} {} ({})",
                        n.text(requirement.name),
                        requirement
                            .version
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default(),
                        source(&requirement.source)
                    ),
                };
                let class = match dep.class {
                    DepClass::Normal => "dep",
                    DepClass::Test => "test-dep",
                    DepClass::Build => "build-dep",
                };
                writeln!(out, "  {class} {} -> {target}", n.text(dep.name))?;
            }
        }
        if shows("features") {
            for feature in &package.features {
                let enables: Vec<&str> = feature.enables.iter().map(|&name| n.text(name)).collect();
                writeln!(out, "  feature {} = [{}]", n.text(feature.name), enables.join(", "))?;
            }
        }
        Ok(())
    })?;
    if scope.explain {
        writeln!(out, "state: {}", state(&run.state))?;
        writeln!(
            out,
            "recomputed {}: {}",
            run.recomputed.len(),
            run.recomputed.join(", ")
        )?;
        writeln!(out, "reread {}: {}", run.reread.len(), run.reread.join(", "))?;
        writeln!(
            out,
            "statted {}, read {}, parsed {} bytes",
            run.statted, run.read, run.parsed
        )?;
    }
    Ok(())
}
